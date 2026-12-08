use super::model::{PlaybackState, PlaybackStatus};
use mpris_server::{Metadata, PlaybackStatus as MprisPlaybackStatus, Time, TrackId};
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{runtime, sync::mpsc as tokio_mpsc, task::LocalSet};
use zbus::{self, fdo, object_server::InterfaceRef, object_server::SignalEmitter};

const ARTWORK_DIR: &str = "/tmp/ytui";
const MPRIS_OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";

#[derive(Debug)]
pub(super) enum MprisCommand {
    Next,
    Previous,
    Pause,
    PlayPause,
    Stop,
    Play,
    Seek(i64),
    SetPosition { track_id: String, position: i64 },
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MprisTrack {
    id: String,
    video_id: String,
    title: String,
    artist: String,
    album: Option<String>,
    length: i64,
    art_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MprisSnapshot {
    status: MprisPlaybackStatus,
    track: Option<MprisTrack>,
    position: i64,
    can_go_next: bool,
    can_go_previous: bool,
    can_play: bool,
    can_pause: bool,
    can_seek: bool,
}

impl MprisSnapshot {
    pub(super) fn from_playback(playback: &PlaybackState, has_player: bool) -> Self {
        let track = playback.track.as_ref().map(|track| MprisTrack {
            id: track_id(&track.video_id),
            video_id: track.video_id.clone(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            length: seconds_to_micros(playback.duration),
            art_url: track.art_url.clone(),
        });
        let queue_index = playback.queue_index;
        Self {
            status: match playback.status {
                PlaybackStatus::Resolving | PlaybackStatus::Loading | PlaybackStatus::Playing => {
                    MprisPlaybackStatus::Playing
                }
                PlaybackStatus::Paused => MprisPlaybackStatus::Paused,
                PlaybackStatus::Idle | PlaybackStatus::Stopped | PlaybackStatus::Error => {
                    MprisPlaybackStatus::Stopped
                }
            },
            position: seconds_to_micros(playback.position),
            can_go_next: queue_index.is_some_and(|index| index + 1 < playback.queue.len()),
            can_go_previous: queue_index.is_some_and(|index| index > 0),
            can_play: track.is_some(),
            can_pause: has_player,
            can_seek: has_player && playback.duration > 0.0,
            track,
        }
    }

    pub(super) fn track_id(&self) -> Option<&str> {
        self.track.as_ref().map(|track| track.id.as_str())
    }
}

enum MprisUpdate {
    Snapshot(MprisSnapshot),
    Seeked(i64),
}

struct CachedArtwork {
    track_id: String,
    source_url: String,
    local_url: String,
}

struct MprisRootInterface {
    commands: mpsc::Sender<MprisCommand>,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2", introspection_docs = false)]
impl MprisRootInterface {
    async fn raise(&self) -> fdo::Result<()> {
        Ok(())
    }

    async fn quit(&self) -> fdo::Result<()> {
        let _ = self.commands.send(MprisCommand::Quit);
        Ok(())
    }

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn fullscreen(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn set_fullscreen(&self, _fullscreen: bool) -> zbus::Result<()> {
        Ok(())
    }

    #[zbus(property)]
    fn can_set_fullscreen(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn identity(&self) -> String {
        "ytui".to_owned()
    }

    #[zbus(property)]
    fn desktop_entry(&self) -> String {
        String::new()
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct MprisPlayerInterface {
    commands: mpsc::Sender<MprisCommand>,
    playback_status: MprisPlaybackStatus,
    metadata: Metadata,
    position: Time,
    can_go_next: bool,
    can_go_previous: bool,
    can_play: bool,
    can_pause: bool,
    can_seek: bool,
}

impl MprisPlayerInterface {
    fn new(commands: mpsc::Sender<MprisCommand>) -> Self {
        Self {
            commands,
            playback_status: MprisPlaybackStatus::Stopped,
            metadata: metadata(None),
            position: Time::ZERO,
            can_go_next: false,
            can_go_previous: false,
            can_play: false,
            can_pause: false,
            can_seek: false,
        }
    }
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player", introspection_docs = false)]
impl MprisPlayerInterface {
    async fn next(&self) -> fdo::Result<()> {
        let _ = self.commands.send(MprisCommand::Next);
        Ok(())
    }

    async fn previous(&self) -> fdo::Result<()> {
        let _ = self.commands.send(MprisCommand::Previous);
        Ok(())
    }

    async fn pause(&self) -> fdo::Result<()> {
        let _ = self.commands.send(MprisCommand::Pause);
        Ok(())
    }

    async fn play_pause(&self) -> fdo::Result<()> {
        let _ = self.commands.send(MprisCommand::PlayPause);
        Ok(())
    }

    async fn stop(&self) -> fdo::Result<()> {
        let _ = self.commands.send(MprisCommand::Stop);
        Ok(())
    }

    async fn play(&self) -> fdo::Result<()> {
        let _ = self.commands.send(MprisCommand::Play);
        Ok(())
    }

    async fn seek(&self, offset: Time) -> fdo::Result<()> {
        let _ = self.commands.send(MprisCommand::Seek(offset.as_micros()));
        Ok(())
    }

    async fn set_position(&self, track_id: TrackId, position: Time) -> fdo::Result<()> {
        let _ = self.commands.send(MprisCommand::SetPosition {
            track_id: track_id.to_string(),
            position: position.as_micros(),
        });
        Ok(())
    }

    async fn open_uri(&self, _uri: String) -> fdo::Result<()> {
        Ok(())
    }

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: Time) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> MprisPlaybackStatus {
        self.playback_status
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn set_rate(&self, _rate: f64) -> zbus::Result<()> {
        Ok(())
    }

    #[zbus(property)]
    fn metadata(&self) -> Metadata {
        self.metadata.clone()
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn set_volume(&self, _volume: f64) -> zbus::Result<()> {
        Ok(())
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> Time {
        self.position
    }

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.can_go_next
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.can_go_previous
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.can_play
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.can_pause
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.can_seek
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn can_control(&self) -> bool {
        true
    }
}

pub(super) struct MprisService {
    updates: Option<tokio_mpsc::UnboundedSender<MprisUpdate>>,
    commands: Receiver<MprisCommand>,
    thread: Option<JoinHandle<()>>,
    stopped: Receiver<()>,
}

impl MprisService {
    pub(super) fn start() -> Self {
        let (update_sender, update_receiver) = tokio_mpsc::unbounded_channel();
        let (command_sender, command_receiver) = mpsc::channel();
        let (stopped_sender, stopped_receiver) = mpsc::channel();
        let thread = thread::spawn(move || {
            run_service(update_receiver, command_sender);
            let _ = stopped_sender.send(());
        });
        Self {
            updates: Some(update_sender),
            commands: command_receiver,
            thread: Some(thread),
            stopped: stopped_receiver,
        }
    }

    pub(super) fn publish(&self, snapshot: MprisSnapshot) {
        if let Some(updates) = &self.updates {
            let _ = updates.send(MprisUpdate::Snapshot(snapshot));
        }
    }

    pub(super) fn seeked(&self, position: f64) {
        if let Some(updates) = &self.updates {
            let _ = updates.send(MprisUpdate::Seeked(seconds_to_micros(position)));
        }
    }

    pub(super) fn try_recv(&self) -> Result<MprisCommand, TryRecvError> {
        self.commands.try_recv()
    }
}

impl Drop for MprisService {
    fn drop(&mut self) {
        self.updates.take();
        let Some(thread) = self.thread.take() else {
            return;
        };
        match self.stopped.recv_timeout(Duration::from_millis(250)) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                let _ = thread.join();
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn run_service(
    updates: tokio_mpsc::UnboundedReceiver<MprisUpdate>,
    commands: mpsc::Sender<MprisCommand>,
) {
    let Ok(runtime) = runtime::Builder::new_current_thread().enable_all().build() else {
        return;
    };
    LocalSet::new().block_on(&runtime, serve(updates, commands));
}

async fn serve(
    mut updates: tokio_mpsc::UnboundedReceiver<MprisUpdate>,
    commands: mpsc::Sender<MprisCommand>,
) {
    let Ok(builder) = zbus::connection::Builder::session() else {
        return;
    };
    let Ok(builder) = builder.serve_at(
        MPRIS_OBJECT_PATH,
        MprisRootInterface {
            commands: commands.clone(),
        },
    ) else {
        return;
    };
    let Ok(builder) = builder.serve_at(MPRIS_OBJECT_PATH, MprisPlayerInterface::new(commands))
    else {
        return;
    };
    let bus_name = format!("org.mpris.MediaPlayer2.ytui.instance{}", std::process::id());
    let Ok(builder) = builder.name(bus_name) else {
        return;
    };
    let Ok(connection) = builder.build().await else {
        return;
    };
    let Ok(player) = connection
        .object_server()
        .interface::<_, MprisPlayerInterface>(MPRIS_OBJECT_PATH)
        .await
    else {
        return;
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok();
    let (artwork_sender, mut artwork_receiver) = tokio_mpsc::unbounded_channel::<CachedArtwork>();
    let mut previous: Option<MprisSnapshot> = None;
    loop {
        let result = tokio::select! {
            update = updates.recv() => {
                let Some(update) = update else { break };
                match update {
                    MprisUpdate::Snapshot(snapshot) => {
                        let artwork_changed = artwork_key(previous.as_ref()) != artwork_key(Some(&snapshot));
                        let result = apply_snapshot(&player, &snapshot, previous.as_ref()).await;
                        if result.is_ok() {
                            if artwork_changed {
                                cache_snapshot_artwork(
                                    client.as_ref(),
                                    &artwork_sender,
                                    &snapshot,
                                );
                            }
                            previous = Some(snapshot);
                        }
                        result
                    }
                    MprisUpdate::Seeked(position) => {
                        let position = Time::from_micros(position);
                        set_position_and_emit_seeked(&player, position).await
                    }
                }
            }
            Some(artwork) = artwork_receiver.recv() => {
                apply_cached_artwork(&player, previous.as_ref(), artwork).await
            }
        };
        if result.is_err() {
            return;
        }
    }
}

fn artwork_key(snapshot: Option<&MprisSnapshot>) -> Option<(&str, &str)> {
    snapshot.and_then(|snapshot| {
        let track = snapshot.track.as_ref()?;
        Some((track.id.as_str(), track.art_url.as_deref()?))
    })
}

fn cache_snapshot_artwork(
    client: Option<&reqwest::Client>,
    sender: &tokio_mpsc::UnboundedSender<CachedArtwork>,
    snapshot: &MprisSnapshot,
) {
    let Some(client) = client.cloned() else {
        return;
    };
    let Some(track) = snapshot.track.as_ref() else {
        return;
    };
    let Some(source_url) = track.art_url.clone() else {
        return;
    };
    let track_id = track.id.clone();
    let sender = sender.clone();
    tokio::task::spawn_local(async move {
        let Some(local_url) = cache_artwork(&client, &source_url).await else {
            return;
        };
        if local_url != source_url {
            let _ = sender.send(CachedArtwork {
                track_id,
                source_url,
                local_url,
            });
        }
    });
}

async fn apply_cached_artwork(
    player: &InterfaceRef<MprisPlayerInterface>,
    current: Option<&MprisSnapshot>,
    artwork: CachedArtwork,
) -> zbus::Result<()> {
    let Some(track) = current
        .and_then(|snapshot| snapshot.track.as_ref())
        .filter(|track| {
            track.id == artwork.track_id && track.art_url.as_deref() == Some(&artwork.source_url)
        })
    else {
        return Ok(());
    };
    let mut track = track.clone();
    track.art_url = Some(artwork.local_url);
    let mut interface = player.get_mut().await;
    interface.metadata = metadata(Some(&track));
    interface.metadata_changed(player.signal_emitter()).await
}

async fn apply_snapshot(
    player: &InterfaceRef<MprisPlayerInterface>,
    snapshot: &MprisSnapshot,
    previous: Option<&MprisSnapshot>,
) -> zbus::Result<()> {
    let mut interface = player.get_mut().await;
    let emitter = player.signal_emitter();
    if previous.is_none_or(|previous| previous.status != snapshot.status) {
        interface.playback_status = snapshot.status;
        interface.playback_status_changed(emitter).await?;
    }
    if previous.is_none_or(|previous| previous.track != snapshot.track) {
        interface.metadata = metadata(snapshot.track.as_ref());
        interface.metadata_changed(emitter).await?;
    }
    if previous.is_none_or(|previous| previous.can_go_next != snapshot.can_go_next) {
        interface.can_go_next = snapshot.can_go_next;
        interface.can_go_next_changed(emitter).await?;
    }
    if previous.is_none_or(|previous| previous.can_go_previous != snapshot.can_go_previous) {
        interface.can_go_previous = snapshot.can_go_previous;
        interface.can_go_previous_changed(emitter).await?;
    }
    if previous.is_none_or(|previous| previous.can_play != snapshot.can_play) {
        interface.can_play = snapshot.can_play;
        interface.can_play_changed(emitter).await?;
    }
    if previous.is_none_or(|previous| previous.can_pause != snapshot.can_pause) {
        interface.can_pause = snapshot.can_pause;
        interface.can_pause_changed(emitter).await?;
    }
    if previous.is_none_or(|previous| previous.can_seek != snapshot.can_seek) {
        interface.can_seek = snapshot.can_seek;
        interface.can_seek_changed(emitter).await?;
    }
    interface.position = Time::from_micros(snapshot.position);
    Ok(())
}

async fn set_position_and_emit_seeked(
    player: &InterfaceRef<MprisPlayerInterface>,
    position: Time,
) -> zbus::Result<()> {
    player.get_mut().await.position = position;
    MprisPlayerInterface::seeked(player.signal_emitter(), position).await
}

fn metadata(track: Option<&MprisTrack>) -> Metadata {
    let Some(track) = track else {
        return Metadata::builder().trackid(TrackId::NO_TRACK).build();
    };
    let track_id = TrackId::try_from(track.id.as_str()).unwrap_or(TrackId::NO_TRACK);
    let mut metadata = Metadata::builder()
        .trackid(track_id)
        .title(track.title.clone())
        .artist([track.artist.clone()])
        .url(format!(
            "https://music.youtube.com/watch?v={}",
            track.video_id
        ));
    if let Some(album) = &track.album {
        metadata = metadata.album(album.clone());
    }
    if let Some(art_url) = &track.art_url {
        metadata = metadata.art_url(art_url.clone());
    }
    if track.length > 0 {
        metadata = metadata.length(Time::from_micros(track.length));
    }
    metadata.build()
}

fn seconds_to_micros(seconds: f64) -> i64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    (seconds * 1_000_000.0).min(i64::MAX as f64) as i64
}

async fn cache_artwork(client: &reqwest::Client, url: &str) -> Option<String> {
    if url.starts_with("file://") {
        return Some(url.to_owned());
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return None;
    }
    let path = artwork_cache_path(url);
    if path.exists() {
        return Some(file_url(&path));
    }
    let response = client.get(url).send().await.ok()?;
    let bytes = response.bytes().await.ok()?;
    if bytes.is_empty() {
        return None;
    }
    let _ = std::fs::create_dir_all(ARTWORK_DIR);
    if tokio::fs::write(&path, bytes).await.is_err() {
        return None;
    }
    Some(file_url(&path))
}

fn artwork_cache_path(url: &str) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    PathBuf::from(ARTWORK_DIR).join(format!("{:016x}.jpg", hasher.finish()))
}

fn file_url(path: &Path) -> String {
    format!("file://{}", path.display())
}

fn track_id(video_id: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut id = "/io/github/itsmenewbie03/ytui/track/".to_owned();
    for byte in video_id.bytes() {
        if byte.is_ascii_alphanumeric() {
            id.push(char::from(byte));
        } else {
            id.push('_');
            id.push(char::from(HEX[usize::from(byte >> 4)]));
            id.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    if video_id.is_empty() {
        id.push_str("unknown");
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::PlaybackTrack;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc as std_mpsc,
        thread,
        time::Duration,
    };
    use zbus::blocking::{Connection, Proxy};

    #[test]
    fn creates_valid_collision_resistant_track_paths() {
        let dashed = track_id("abc-def");
        let underscored = track_id("abc_def");

        assert!(TrackId::try_from(dashed.as_str()).is_ok());
        assert!(TrackId::try_from(underscored.as_str()).is_ok());
        assert_ne!(dashed, underscored);
    }

    #[test]
    fn normalizes_invalid_playback_times() {
        assert_eq!(seconds_to_micros(f64::NAN), 0);
        assert_eq!(seconds_to_micros(-1.0), 0);
        assert_eq!(seconds_to_micros(1.25), 1_250_000);
    }

    #[test]
    fn exposes_playback_metadata_and_queue_capabilities() {
        let first = PlaybackTrack {
            video_id: "first-id".to_owned(),
            title: "First".to_owned(),
            artist: "Artist".to_owned(),
            album: Some("Album".to_owned()),
            art_url: Some("https://example.com/art.jpg".to_owned()),
            duration: Some("3:00".to_owned()),
            views: None,
            likes: None,
        };
        let second = PlaybackTrack {
            video_id: "second-id".to_owned(),
            title: "Second".to_owned(),
            artist: "Artist".to_owned(),
            album: None,
            art_url: None,
            duration: Some("4:00".to_owned()),
            views: None,
            likes: None,
        };
        let playback = PlaybackState {
            queue: vec![first.clone(), second],
            queue_index: Some(0),
            track: Some(first),
            status: PlaybackStatus::Playing,
            position: 1.25,
            duration: 180.0,
            ..Default::default()
        };

        let snapshot = MprisSnapshot::from_playback(&playback, true);

        assert_eq!(snapshot.status, MprisPlaybackStatus::Playing);
        assert_eq!(snapshot.position, 1_250_000);
        assert!(snapshot.can_go_next);
        assert!(!snapshot.can_go_previous);
        assert!(snapshot.can_pause);
        assert!(snapshot.can_seek);
        assert_eq!(
            snapshot.track.as_ref().map(|track| track.length),
            Some(180_000_000)
        );
        assert_eq!(
            snapshot
                .track
                .as_ref()
                .and_then(|track| track.art_url.as_deref()),
            Some("https://example.com/art.jpg")
        );
    }

    #[test]
    fn exposes_capabilities_at_every_queue_boundary() {
        let cases = [
            (0, None, false, false),
            (2, None, false, false),
            (1, Some(0), false, false),
            (3, Some(0), true, false),
            (3, Some(1), true, true),
            (3, Some(2), false, true),
        ];

        for (queue_len, queue_index, expected_next, expected_previous) in cases {
            let queue = (0..queue_len)
                .map(|index| test_track(&format!("track-{index}"), None))
                .collect::<Vec<_>>();
            let track = queue_index.and_then(|index| queue.get(index).cloned());
            let playback = PlaybackState {
                queue,
                queue_index,
                track,
                ..Default::default()
            };

            let snapshot = MprisSnapshot::from_playback(&playback, false);

            assert_eq!(snapshot.can_go_next, expected_next);
            assert_eq!(snapshot.can_go_previous, expected_previous);
        }
    }

    #[test]
    fn maps_artwork_to_a_local_cache_file() {
        let url = "https://example.com/art.jpg";
        let path = artwork_cache_path(url);

        assert!(path.starts_with(ARTWORK_DIR));
        assert_eq!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("jpg")
        );
        assert_eq!(artwork_cache_path(url), path);
        assert_ne!(artwork_cache_path("https://example.com/other.jpg"), path);
        assert!(file_url(&path).starts_with("file:///tmp/ytui/"));
    }

    #[test]
    #[ignore = "requires dbus-run-session and playerctl"]
    fn registers_with_a_session_bus() {
        let service = MprisService::start();
        let art_url = "https://example.com/art.jpg".to_owned();
        let cached_path = artwork_cache_path(&art_url);
        std::fs::create_dir_all(ARTWORK_DIR).expect("cache directory should be creatable");
        std::fs::write(&cached_path, b"fake-artwork").expect("seeded artwork should be writable");
        let expected_file_url = file_url(&cached_path);
        let first = PlaybackTrack {
            video_id: "test-id".to_owned(),
            title: "Test Track".to_owned(),
            artist: "Test Artist".to_owned(),
            album: Some("Test Album".to_owned()),
            art_url: Some(art_url),
            duration: Some("1:00".to_owned()),
            views: None,
            likes: None,
        };
        let second = test_track("second-id", None);
        let mut playback = PlaybackState {
            queue: vec![first.clone(), second.clone()],
            queue_index: Some(0),
            track: Some(first.clone()),
            status: PlaybackStatus::Paused,
            duration: 60.0,
            ..Default::default()
        };
        service.publish(MprisSnapshot::from_playback(&playback, true));
        let player_name = (0..20).find_map(|_| {
            let output = std::process::Command::new("playerctl")
                .arg("--list-all")
                .output()
                .expect("playerctl should be available");
            let players = String::from_utf8_lossy(&output.stdout);
            if let Some(player) = players.lines().find(|player| player.starts_with("ytui")) {
                return Some(player.to_owned());
            }
            std::thread::sleep(Duration::from_millis(50));
            None
        });
        let player_name = player_name.expect("ytui MPRIS service should register");
        let connection = Connection::session().expect("session bus should be available");
        let destination = format!("org.mpris.MediaPlayer2.{player_name}");
        let player = Proxy::new(
            &connection,
            destination.as_str(),
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
        )
        .expect("MPRIS player proxy should be created");

        let artwork_present = (0..20).any(|_| {
            let output = std::process::Command::new("playerctl")
                .args(["--player", &player_name, "metadata", "mpris:artUrl"])
                .output()
                .expect("playerctl should read metadata");
            let metadata = String::from_utf8_lossy(&output.stdout);
            if metadata.trim() == expected_file_url {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
            false
        });
        assert!(artwork_present, "ytui should publish a local mpris:artUrl");

        let album_present = (0..20).any(|_| {
            let output = std::process::Command::new("playerctl")
                .args(["--player", &player_name, "metadata", "xesam:album"])
                .output()
                .expect("playerctl should read metadata");
            let metadata = String::from_utf8_lossy(&output.stdout);
            if metadata.trim() == "Test Album" {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
            false
        });
        assert!(album_present, "ytui should publish xesam:album");
        assert!(
            wait_for_capabilities(&player, true, false),
            "the first queue item should only expose Next"
        );
        assert_unknown_property(player.get_property::<String>("LoopStatus"), "LoopStatus");
        assert_unknown_property(player.get_property::<bool>("Shuffle"), "Shuffle");
        let introspection = player
            .introspect()
            .expect("the MPRIS object should be introspectable");
        assert!(!introspection.contains("property name=\"LoopStatus\""));
        assert!(!introspection.contains("property name=\"Shuffle\""));

        let listener =
            TcpListener::bind("127.0.0.1:0").expect("the delayed artwork server should bind");
        let slow_art_url = format!(
            "http://{}/art.jpg",
            listener
                .local_addr()
                .expect("the delayed artwork server should have an address")
        );
        let (requested_sender, requested_receiver) = std_mpsc::channel();
        let (release_sender, release_receiver) = std_mpsc::channel();
        let artwork_server = thread::spawn(move || {
            let (mut stream, _) = listener
                .accept()
                .expect("the delayed artwork server should accept a request");
            let mut request = [0_u8; 1];
            stream
                .read_exact(&mut request)
                .expect("the delayed artwork server should read the request");
            requested_sender
                .send(())
                .expect("the test should observe the artwork request");
            release_receiver
                .recv_timeout(Duration::from_secs(5))
                .expect("the test should release the artwork response");
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfake",
                )
                .expect("the delayed artwork server should send a response");
        });

        let mut delayed_second = second;
        delayed_second.art_url = Some(slow_art_url);
        playback.queue[1] = delayed_second.clone();
        playback.queue_index = Some(1);
        playback.track = Some(delayed_second);
        service.publish(MprisSnapshot::from_playback(&playback, true));
        requested_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("ytui should request the new artwork");
        let last_item_updated = wait_for_capabilities(&player, false, true);

        playback.queue_index = Some(0);
        playback.track = Some(first);
        service.publish(MprisSnapshot::from_playback(&playback, true));
        let first_item_restored = wait_for_capabilities(&player, true, false);

        release_sender
            .send(())
            .expect("the delayed artwork response should be released");
        artwork_server
            .join()
            .expect("the delayed artwork server should stop");
        assert!(
            last_item_updated,
            "capabilities should update before artwork finishes downloading"
        );
        assert!(
            first_item_restored,
            "artwork downloads should not block later capability updates"
        );

        let command_sent = (0..20).any(|_| {
            let status = std::process::Command::new("playerctl")
                .args(["--player", &player_name, "play-pause"])
                .status()
                .expect("playerctl should send a command");
            if status.success() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
            false
        });
        assert!(command_sent, "playerctl should accept the command");
        for _ in 0..20 {
            if matches!(service.try_recv(), Ok(MprisCommand::PlayPause)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("ytui did not receive the MPRIS command");
    }

    fn test_track(video_id: &str, art_url: Option<String>) -> PlaybackTrack {
        PlaybackTrack {
            video_id: video_id.to_owned(),
            title: video_id.to_owned(),
            artist: "Test Artist".to_owned(),
            album: None,
            art_url,
            duration: Some("1:00".to_owned()),
            views: None,
            likes: None,
        }
    }

    fn wait_for_capabilities(
        player: &Proxy<'_>,
        expected_next: bool,
        expected_previous: bool,
    ) -> bool {
        (0..20).any(|_| {
            let can_go_next = player.get_property::<bool>("CanGoNext").ok();
            let can_go_previous = player.get_property::<bool>("CanGoPrevious").ok();
            if can_go_next == Some(expected_next) && can_go_previous == Some(expected_previous) {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
            false
        })
    }

    fn assert_unknown_property<T>(result: zbus::Result<T>, property: &str) {
        let Err(error) = result else {
            panic!("{property} should be absent")
        };
        assert!(
            matches!(
                error,
                zbus::Error::FDO(ref error)
                    if matches!(**error, zbus::fdo::Error::UnknownProperty(_))
            ),
            "{property} should be absent, got {error:?}"
        );
    }
}
