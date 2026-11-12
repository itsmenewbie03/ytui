use super::{SoundProofState, SoundProofStore};
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::SystemTime,
};
use tokio::runtime::Runtime;

pub enum SoundProofLoadResult {
    Loaded {
        directory: super::ArtistDirectory,
        modified: Option<SystemTime>,
        from_download: bool,
    },
    Failed(String),
}

pub struct SoundProofLoader {
    store: Option<SoundProofStore>,
    receiver: Option<Receiver<SoundProofLoadResult>>,
    requested: bool,
    next_attempt: Option<SystemTime>,
}

impl Default for SoundProofLoader {
    fn default() -> Self {
        Self::new()
    }
}

impl SoundProofLoader {
    pub fn new() -> Self {
        let store = SoundProofStore::new().ok();
        Self {
            store,
            receiver: None,
            requested: false,
            next_attempt: None,
        }
    }

    pub fn request(&mut self, runtime: &Runtime, state: &mut SoundProofState) {
        let Some(store) = self.store.clone() else {
            state.last_error = Some("SoundProof cache path unavailable".to_owned());
            return;
        };
        if self.receiver.is_some() {
            return;
        }
        let now = SystemTime::now();
        if self.next_attempt.is_some_and(|next| now < next) && self.requested {
            return;
        }
        let need_cache = !self.requested && state.directory.is_none();
        let refresh_due = store.is_refresh_due(now);
        if !need_cache && !refresh_due {
            self.requested = true;
            return;
        }

        self.requested = true;
        self.next_attempt = Some(SoundProofStore::retry_after(now));
        state.loading = true;
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        runtime.spawn(async move {
            let result = load_async(store, need_cache, refresh_due).await;
            let _ = tx.send(result);
        });
    }

    pub fn poll(&mut self, state: &mut SoundProofState) {
        let Some(receiver) = &self.receiver else {
            return;
        };
        match receiver.try_recv() {
            Ok(SoundProofLoadResult::Loaded {
                directory,
                modified,
                from_download,
            }) => {
                state.directory = Some(directory);
                state.last_updated = modified.or(state.last_updated);
                state.loading = false;
                if from_download {
                    state.last_error = None;
                    self.next_attempt = None;
                }
                self.receiver = None;
            }
            Ok(SoundProofLoadResult::Failed(error)) => {
                state.loading = false;
                state.last_error = Some(error);
                self.receiver = None;
            }
            Err(TryRecvError::Disconnected) => {
                state.loading = false;
                state.last_error = Some("SoundProof loader task stopped unexpectedly".to_owned());
                self.receiver = None;
            }
            Err(TryRecvError::Empty) => {}
        }
    }
}

async fn load_async(
    store: SoundProofStore,
    need_cache: bool,
    refresh_due: bool,
) -> SoundProofLoadResult {
    if need_cache {
        let cached = tokio::task::spawn_blocking({
            let store = store.clone();
            move || store.load_cached()
        })
        .await;
        match cached {
            Ok(Ok(Some(loaded))) => {
                if !refresh_due {
                    return SoundProofLoadResult::Loaded {
                        directory: loaded.directory,
                        modified: loaded.modified,
                        from_download: false,
                    };
                }
                return match store.download().await {
                    Ok(fresh) => SoundProofLoadResult::Loaded {
                        directory: fresh.directory,
                        modified: fresh.modified,
                        from_download: true,
                    },
                    Err(_) => SoundProofLoadResult::Loaded {
                        directory: loaded.directory,
                        modified: loaded.modified,
                        from_download: false,
                    },
                };
            }
            Ok(Ok(None)) => {}
            Ok(Err(error)) => {
                if !refresh_due {
                    return SoundProofLoadResult::Failed(error);
                }
            }
            Err(error) => {
                return SoundProofLoadResult::Failed(format!(
                    "SoundProof cache read task failed: {error}"
                ));
            }
        }
    }

    if refresh_due || need_cache {
        match store.download().await {
            Ok(fresh) => SoundProofLoadResult::Loaded {
                directory: fresh.directory,
                modified: fresh.modified,
                from_download: true,
            },
            Err(error) => SoundProofLoadResult::Failed(error),
        }
    } else {
        SoundProofLoadResult::Failed("no SoundProof update needed".to_owned())
    }
}
