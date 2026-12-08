use super::{ArtistRecord, LiveArtistStatus, VoteSide, VoteTarget, api};
use std::{
    collections::HashMap,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, SystemTime},
};
use tokio::runtime::Runtime;

/// Server votes replace the dump entry until a newer dump is likely downloaded.
const LIVE_OVERRIDE_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LiveState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed,
}

struct LiveOverride {
    record: ArtistRecord,
    fetched_at: SystemTime,
}

enum LiveResult {
    Status {
        target: VoteTarget,
        outcome: Result<Option<LiveArtistStatus>, String>,
    },
    Voted {
        target: VoteTarget,
        outcome: Result<(), String>,
    },
}

/// Reads SoundProof server votes while the player is open and remembers the local overrides.
///
/// The skip decision stays on the daily dump; nothing is sent until the player asks for the
/// current artist's votes or the user votes.
pub struct SoundProofLive {
    receiver: Option<Receiver<LiveResult>>,
    target: Option<VoteTarget>,
    state: LiveState,
    status: Option<LiveArtistStatus>,
    voting: bool,
    /// A fetch requested while another request was still in flight.
    pending: bool,
    last_error: Option<String>,
    overrides: HashMap<String, LiveOverride>,
}

impl Default for SoundProofLive {
    fn default() -> Self {
        Self::new()
    }
}

impl SoundProofLive {
    pub fn new() -> Self {
        Self {
            receiver: None,
            target: None,
            state: LiveState::Idle,
            status: None,
            voting: false,
            pending: false,
            last_error: None,
            overrides: HashMap::new(),
        }
    }

    pub fn state(&self) -> LiveState {
        self.state
    }

    pub fn status(&self) -> Option<&LiveArtistStatus> {
        self.status.as_ref()
    }

    pub fn voting(&self) -> bool {
        self.voting
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.last_error.take()
    }

    /// Reads the current artist unless it was already read, successfully or not.
    pub fn load_status(&mut self, runtime: &Runtime, target: VoteTarget) {
        if self.target.as_ref() == Some(&target) {
            return;
        }
        self.request_status(runtime, target);
    }

    /// Reads the current artist even when it was already read, retrying a failed read.
    pub fn reload_status(&mut self, runtime: &Runtime, target: VoteTarget) {
        self.request_status(runtime, target);
    }

    /// Votes for the current artist, or removes the vote when it is for the same side.
    pub fn vote(&mut self, runtime: &Runtime, side: VoteSide) -> bool {
        if self.voting || self.receiver.is_some() || self.state != LiveState::Ready {
            return false;
        }
        if self.status.as_ref().is_some_and(|status| status.verified) {
            return false;
        }
        let Some(target) = self.target.clone() else {
            return false;
        };
        self.voting = true;
        self.last_error = None;
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        runtime.spawn(async move {
            let outcome = api::vote(&target.name, side).await;
            let _ = sender.send(LiveResult::Voted { target, outcome });
        });
        true
    }

    /// Applies completed requests. Returns true when the local artist overrides changed.
    pub fn poll(&mut self, runtime: &Runtime) -> bool {
        let Some(receiver) = self.receiver.as_ref() else {
            return false;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.receiver = None;
                self.voting = false;
                if self.state == LiveState::Loading {
                    self.state = LiveState::Failed;
                }
                return false;
            }
        };
        self.receiver = None;
        let changed = match result {
            LiveResult::Status { target, outcome } => {
                let is_current = self.target.as_ref() == Some(&target);
                match outcome {
                    Ok(Some(status)) => {
                        self.remember(&target, &status);
                        if is_current {
                            self.state = LiveState::Ready;
                            self.status = Some(status);
                        }
                        true
                    }
                    Ok(None) => {
                        self.overrides.remove(&target.id);
                        if is_current {
                            self.state = LiveState::Ready;
                            self.status = None;
                        }
                        true
                    }
                    Err(_) => {
                        if is_current {
                            self.state = LiveState::Failed;
                        }
                        false
                    }
                }
            }
            LiveResult::Voted { target, outcome } => {
                self.voting = false;
                match outcome {
                    Ok(()) => {
                        if self.target.as_ref() == Some(&target) {
                            self.state = LiveState::Loading;
                            self.status = None;
                            self.spawn_status(runtime, target);
                        }
                        false
                    }
                    Err(error) => {
                        if self.target.as_ref() == Some(&target) {
                            self.last_error = Some(error);
                        }
                        false
                    }
                }
            }
        };
        self.serve_pending(runtime);
        changed
    }

    /// The non-expired server overrides, newest data layered over the daily dump.
    pub fn active_overrides(&mut self) -> Vec<ArtistRecord> {
        let now = SystemTime::now();
        self.overrides.retain(|_, entry| {
            now.duration_since(entry.fetched_at)
                .map_or(true, |age| age < LIVE_OVERRIDE_LIFETIME)
        });
        self.overrides
            .values()
            .map(|entry| entry.record.clone())
            .collect()
    }

    fn request_status(&mut self, runtime: &Runtime, target: VoteTarget) {
        self.target = Some(target.clone());
        self.state = LiveState::Loading;
        self.status = None;
        if self.receiver.is_some() {
            // The in-flight request belongs to another artist; fetch this one when it finishes.
            self.pending = true;
            return;
        }
        self.spawn_status(runtime, target);
    }

    fn spawn_status(&mut self, runtime: &Runtime, target: VoteTarget) {
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        runtime.spawn(async move {
            let outcome = api::fetch_status(&target.name).await;
            let _ = sender.send(LiveResult::Status { target, outcome });
        });
    }

    fn serve_pending(&mut self, runtime: &Runtime) {
        if !self.pending || self.receiver.is_some() {
            return;
        }
        self.pending = false;
        if let Some(target) = self.target.clone() {
            self.state = LiveState::Loading;
            self.status = None;
            self.spawn_status(runtime, target);
        }
    }

    fn remember(&mut self, target: &VoteTarget, status: &LiveArtistStatus) {
        let record = status.to_record(target);
        self.overrides.insert(
            record.id.clone(),
            LiveOverride {
                record,
                fetched_at: SystemTime::now(),
            },
        );
    }
}
