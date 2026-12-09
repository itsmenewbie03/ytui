use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Child, ChildStderr, Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use std::os::unix::process::CommandExt;

static NEXT_SOCKET_ID: AtomicU64 = AtomicU64::new(0);
static PLAYBACK_LOG: OnceLock<Option<PlaybackLog>> = OnceLock::new();
const MIX_FILTER_LABEL: &str = "ytui_mix";
const MIX_LOW_PASS_TARGET: &str = "lowpass@ytui_lp";
const MIX_HIGH_PASS_TARGET: &str = "highpass@ytui_hp";
const MIX_NEUTRAL_LOW_PASS_HZ: f64 = 20_000.0;
const MIX_NEUTRAL_HIGH_PASS_HZ: f64 = 20.0;
const FIRST_COMMAND_REQUEST_ID: u64 = 100;
const TRACE_ENV: &str = "YTUI_PLAYBACK_TRACE";

struct PlaybackLog {
    path: PathBuf,
    file: Mutex<File>,
}

pub enum PlayerEvent {
    FileLoaded,
    Position(f64),
    Seeked(f64),
    Duration(f64),
    Paused(bool),
    EndOfFile,
    Diagnostic(String),
    Error(String),
}

#[derive(Clone, Debug, Default)]
pub struct StartOptions {
    pub start_seconds: Option<f64>,
    pub paused: bool,
    pub volume: Option<f64>,
    pub speed: Option<f64>,
}

pub struct MpvPlayer {
    id: u64,
    child: Child,
    command_stream: UnixStream,
    events: Receiver<PlayerEvent>,
    socket_path: PathBuf,
    pending_commands: Arc<Mutex<HashMap<u64, String>>>,
    next_request_id: u64,
}

pub fn playback_log_path() -> Option<PathBuf> {
    playback_log().map(|log| log.path.clone())
}

pub fn copy_to_clipboard(text: &str) -> io::Result<()> {
    let commands: [(&str, &[&str]); 3] = [
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];
    let mut last_error = None;

    for (program, args) in commands {
        let mut child = match Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                last_error = Some(error);
                continue;
            }
            Err(error) => return Err(error),
        };

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes())?;
        }
        let status = child.wait()?;
        if status.success() {
            return Ok(());
        }
        last_error = Some(io::Error::other(format!("{program} exited with {status}")));
    }

    Err(last_error.unwrap_or_else(|| io::Error::other("no clipboard command is available")))
}

impl MpvPlayer {
    pub fn start(url: &str) -> io::Result<Self> {
        Self::start_with(url, StartOptions::default())
    }

    pub fn start_with(url: &str, options: StartOptions) -> io::Result<Self> {
        let id = NEXT_SOCKET_ID.fetch_add(1, Ordering::Relaxed);
        let socket_path =
            std::env::temp_dir().join(format!("ytui-mpv-{}-{id}.sock", std::process::id()));
        let _ = fs::remove_file(&socket_path);

        let mut command = Command::new("mpv");
        // mpv rebuilds the chain from this initial graph whenever it seeks, so
        // every deck must start neutral. Otherwise an entry high-pass applied by
        // an earlier transition would return the first time the user seeks.
        let mix_filter_graph = format!(
            "@ytui_mix:lavfi=[lowpass@ytui_lp=f={MIX_NEUTRAL_LOW_PASS_HZ:.0},highpass@ytui_hp=f={MIX_NEUTRAL_HIGH_PASS_HZ:.0}]"
        );
        command
            .arg("--idle=yes")
            .arg("--no-video")
            .arg("--input-terminal=no")
            .arg("--msg-level=all=warn")
            .arg("--audio-pitch-correction=yes")
            // Keep one filter graph alive for the deck's whole lifetime. Automix
            // changes its coefficients in place; replacing `af` while audio is
            // running resets libavfilter state and can create discontinuities.
            .arg(format!("--af={mix_filter_graph}"))
            .arg(format!("--input-ipc-server={}", socket_path.display()));
        if let Some(start_seconds) = options.start_seconds {
            command.arg(format!("--start={}", start_seconds.max(0.0)));
        }
        if options.paused {
            command.arg("--pause=yes");
        }
        if let Some(volume) = options.volume {
            command.arg(format!("--volume={}", volume.clamp(0.0, 100.0)));
        }
        if let Some(speed) = options.speed {
            command.arg(format!("--speed={}", speed.clamp(0.5, 2.0)));
        }
        command
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // Tie mpv's lifetime to ytui so audio never outlives the process, even if
        // the destructors never run (SIGTERM, closed terminal, panic abort).
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;

        let command_stream = match connect(&mut child, &socket_path) {
            Ok(stream) => stream,
            Err(error) => {
                stop_child(&mut child, &socket_path);
                return Err(error);
            }
        };
        let reader_stream = match command_stream.try_clone() {
            Ok(stream) => stream,
            Err(error) => {
                stop_child(&mut child, &socket_path);
                return Err(error);
            }
        };
        let (event_sender, events) = mpsc::channel();
        let pending_commands = Arc::new(Mutex::new(HashMap::new()));
        let stderr = child.stderr.take();
        let stderr_sender = event_sender.clone();
        let response_commands = Arc::clone(&pending_commands);
        let child_id = id;
        thread::spawn(move || {
            read_events(reader_stream, event_sender, response_commands, child_id)
        });
        if let Some(stderr) = stderr {
            thread::spawn(move || read_stderr(stderr, stderr_sender, child_id));
        }

        let mut player = Self {
            id,
            child,
            command_stream,
            events,
            socket_path,
            pending_commands,
            next_request_id: FIRST_COMMAND_REQUEST_ID,
        };
        write_playback_log(id, &format!("spawned mpv pid={}", player.child.id()));
        player.command(json!(["observe_property", 1, "time-pos"]))?;
        player.command(json!(["observe_property", 2, "duration"]))?;
        player.command(json!(["observe_property", 3, "pause"]))?;
        player.command(json!(["request_log_messages", "warn"]))?;

        Ok(player)
    }

    pub fn set_paused(&mut self, paused: bool) -> io::Result<()> {
        self.command(json!(["set_property", "pause", paused]))
    }

    pub fn set_volume(&mut self, volume: f64) -> io::Result<()> {
        self.command(json!(["set_property", "volume", volume.clamp(0.0, 100.0)]))
    }

    pub fn set_speed(&mut self, speed: f64) -> io::Result<()> {
        self.command(json!(["set_property", "speed", speed.clamp(0.5, 2.0)]))
    }

    pub fn set_mix_filters(
        &mut self,
        low_pass_hz: Option<f64>,
        high_pass_hz: Option<f64>,
    ) -> io::Result<()> {
        let low_pass = mix_low_pass_hz(low_pass_hz);
        let high_pass = mix_high_pass_hz(high_pass_hz);
        self.command(json!([
            "af-command",
            MIX_FILTER_LABEL,
            "frequency",
            format!("{low_pass:.0}"),
            MIX_LOW_PASS_TARGET
        ]))?;
        self.command(json!([
            "af-command",
            MIX_FILTER_LABEL,
            "frequency",
            format!("{high_pass:.0}"),
            MIX_HIGH_PASS_TARGET
        ]))
    }

    pub fn seek(&mut self, seconds: f64) -> io::Result<()> {
        self.command(json!(["seek", seconds, "relative", "exact"]))?;
        self.command_with_request(json!(["get_property", "time-pos"]), 4)
    }

    pub fn seek_absolute(&mut self, seconds: f64) -> io::Result<()> {
        self.command(json!(["seek", seconds, "absolute", "exact"]))?;
        self.command_with_request(json!(["get_property", "time-pos"]), 4)
    }

    pub fn try_recv(&self) -> Result<PlayerEvent, TryRecvError> {
        self.events.try_recv()
    }

    fn command(&mut self, command: Value) -> io::Result<()> {
        let request_id = self.next_request_id;
        self.next_request_id = self.next_request_id.saturating_add(1);
        self.command_with_request(command, request_id)
    }

    fn command_with_request(&mut self, command: Value, request_id: u64) -> io::Result<()> {
        let summary = command.to_string();
        if let Ok(mut pending) = self.pending_commands.lock() {
            pending.insert(request_id, summary.clone());
        }
        if playback_trace_enabled() {
            write_playback_log(
                self.id,
                &format!("-> request={request_id} command={summary}"),
            );
        }
        let result = serde_json::to_writer(
            &mut self.command_stream,
            &json!({ "command": command, "request_id": request_id }),
        )
        .map_err(io::Error::other)
        .and_then(|()| self.command_stream.write_all(b"\n"))
        .and_then(|()| self.command_stream.flush());
        if let Err(error) = &result {
            if let Ok(mut pending) = self.pending_commands.lock() {
                pending.remove(&request_id);
            }
            write_playback_log(
                self.id,
                &format!("!! request={request_id} write failed: {error}"),
            );
        }
        result
    }
}

impl Drop for MpvPlayer {
    fn drop(&mut self) {
        let _ = self.command(json!(["quit"]));
        thread::sleep(Duration::from_millis(50));
        stop_child(&mut self.child, &self.socket_path);
    }
}

fn stop_child(child: &mut Child, socket_path: &PathBuf) {
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
    let _ = fs::remove_file(socket_path);
}

fn mix_low_pass_hz(hz: Option<f64>) -> f64 {
    hz.unwrap_or(MIX_NEUTRAL_LOW_PASS_HZ)
        .clamp(20.0, MIX_NEUTRAL_LOW_PASS_HZ)
}

fn mix_high_pass_hz(hz: Option<f64>) -> f64 {
    hz.unwrap_or(MIX_NEUTRAL_HIGH_PASS_HZ)
        .clamp(MIX_NEUTRAL_HIGH_PASS_HZ, 20_000.0)
}

fn connect(child: &mut Child, socket_path: &PathBuf) -> io::Result<UnixStream> {
    for _ in 0..50 {
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "mpv exited before IPC was ready: {status}"
            )));
        }
        match UnixStream::connect(socket_path) {
            Ok(stream) => return Ok(stream),
            Err(_) => thread::sleep(Duration::from_millis(20)),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "timed out waiting for mpv IPC socket",
    ))
}

fn read_events(
    stream: UnixStream,
    sender: mpsc::Sender<PlayerEvent>,
    pending_commands: Arc<Mutex<HashMap<u64, String>>>,
    player_id: u64,
) {
    for line in BufReader::new(stream).lines().map_while(Result::ok) {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            write_playback_log(player_id, "<- invalid JSON response from mpv");
            continue;
        };

        if let Some(request_id) = message.get("request_id").and_then(Value::as_u64) {
            let event = handle_command_response(&message, &pending_commands, player_id);
            if request_id == 4
                && let Some(position) = message.get("data").and_then(Value::as_f64)
            {
                if sender.send(PlayerEvent::Seeked(position)).is_err() {
                    break;
                }
            } else if event.is_some_and(|event| sender.send(event).is_err()) {
                break;
            }
            continue;
        }

        let event = match message.get("event").and_then(Value::as_str) {
            Some("file-loaded") => Some(PlayerEvent::FileLoaded),
            Some("end-file") => match message.get("reason").and_then(Value::as_str) {
                Some("eof") => Some(PlayerEvent::EndOfFile),
                Some("stop" | "quit" | "redirect") => None,
                Some(reason) => {
                    let detail = message
                        .get("file_error")
                        .and_then(Value::as_str)
                        .unwrap_or(reason);
                    Some(PlayerEvent::Error(format!("playback ended: {detail}")))
                }
                None => None,
            },
            Some("log-message") => {
                let prefix = message
                    .get("prefix")
                    .and_then(Value::as_str)
                    .unwrap_or("mpv");
                let level = message
                    .get("level")
                    .and_then(Value::as_str)
                    .unwrap_or("warn");
                let diagnostic = message
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(|text| format!("[{prefix}/{level}] {}", redact_stream_url(text)));
                if let Some(diagnostic) = &diagnostic {
                    write_playback_log(player_id, diagnostic);
                }
                diagnostic.map(PlayerEvent::Diagnostic)
            }
            Some("property-change") => property_event(&message),
            _ => message
                .get("error")
                .and_then(Value::as_str)
                .filter(|error| *error != "success")
                .map(|error| PlayerEvent::Error(error.to_owned())),
        };

        if event.is_some_and(|event| sender.send(event).is_err()) {
            break;
        }
    }
}

fn read_stderr(stderr: ChildStderr, sender: mpsc::Sender<PlayerEvent>, player_id: u64) {
    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
        let message = line.trim();
        if !message.is_empty() {
            let message = redact_stream_url(message);
            write_playback_log(player_id, &format!("stderr: {message}"));
            if sender.send(PlayerEvent::Diagnostic(message)).is_err() {
                break;
            }
        }
    }
}

fn handle_command_response(
    message: &Value,
    pending_commands: &Mutex<HashMap<u64, String>>,
    player_id: u64,
) -> Option<PlayerEvent> {
    let request_id = message.get("request_id")?.as_u64()?;
    let command = pending_commands
        .lock()
        .ok()
        .and_then(|mut pending| pending.remove(&request_id))
        .unwrap_or_else(|| "<unknown command>".to_owned());
    let error = message
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("missing error status");
    if error != "success" || playback_trace_enabled() {
        write_playback_log(
            player_id,
            &format!("<- request={request_id} error={error} command={command}"),
        );
    }
    let log = playback_log_path()
        .map(|path| format!("; log={}", path.display()))
        .unwrap_or_default();
    (error != "success").then(|| {
        let summary =
            format!("command failed: {error}; request={request_id}; command={command}{log}");
        // Filter updates are cosmetic to playback. A rejected one should be
        // visible in the log and diagnostics, but never tear down the song.
        if command.contains("\"af-command\"") && command.contains(MIX_FILTER_LABEL) {
            PlayerEvent::Diagnostic(summary)
        } else {
            PlayerEvent::Error(summary)
        }
    })
}

fn playback_trace_enabled() -> bool {
    std::env::var_os(TRACE_ENV).is_some_and(|value| value != "0")
}

fn prune_old_logs(directory: &PathBuf) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(7 * 24 * 60 * 60))
        .unwrap_or(UNIX_EPOCH);
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("playback-") && name.ends_with(".log"))
        {
            continue;
        }
        if entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| modified < cutoff)
        {
            let _ = fs::remove_file(path);
        }
    }
}

fn playback_log() -> Option<&'static PlaybackLog> {
    PLAYBACK_LOG
        .get_or_init(|| {
            let directory = dirs::cache_dir()?.join("ytui").join("logs");
            fs::create_dir_all(&directory).ok()?;
            prune_old_logs(&directory);
            let path = directory.join(format!("playback-{}.log", std::process::id()));
            let file = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&path)
                .ok()?;
            Some(PlaybackLog {
                path,
                file: Mutex::new(file),
            })
        })
        .as_ref()
}

fn write_playback_log(player_id: u64, message: &str) {
    write_playback_log_line(&format!("mpv-{player_id}"), message);
}

/// Records an Automix lifecycle event in the playback log.
///
/// IPC tracing is opt-in because it is very chatty, but transition decisions
/// are rare and are exactly what a bug report needs. Keeping these on means a
/// stutter can be diagnosed without asking the listener to reproduce it with
/// `YTUI_PLAYBACK_TRACE=1`.
pub fn log_mix_event(message: &str) {
    write_playback_log_line("mix", message);
}

fn write_playback_log_line(label: &str, message: &str) {
    let Some(log) = playback_log() else {
        return;
    };
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    if let Ok(mut file) = log.file.lock() {
        let _ = writeln!(file, "{millis} {label} {message}");
        let _ = file.flush();
    }
}

fn property_event(message: &Value) -> Option<PlayerEvent> {
    let name = message.get("name")?.as_str()?;
    let data = message.get("data")?;
    match name {
        "time-pos" => data.as_f64().map(PlayerEvent::Position),
        "duration" => data.as_f64().map(PlayerEvent::Duration),
        "pause" => data.as_bool().map(PlayerEvent::Paused),
        _ => None,
    }
}

fn redact_stream_url(message: &str) -> String {
    message
        .split_whitespace()
        .map(|part| {
            if part.contains("googlevideo.com") || part.contains("videoplayback?") {
                "<stream-url>"
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_failures_name_the_request_and_exact_command() {
        let pending = Mutex::new(HashMap::from([(
            123,
            r#"["set_property","volume",42]"#.to_owned(),
        )]));
        let message = json!({
            "request_id": 123,
            "error": "error running command"
        });

        let Some(PlayerEvent::Error(error)) = handle_command_response(&message, &pending, 7) else {
            panic!("expected a correlated command error");
        };
        assert!(error.contains("request=123"));
        assert!(error.contains("set_property"));
        assert!(pending.lock().expect("pending commands").is_empty());
    }

    #[test]
    fn rejected_filter_updates_do_not_stop_playback() {
        let pending = Mutex::new(HashMap::from([(
            124,
            r#"["af-command","ytui_mix","frequency","7000","lowpass@ytui_lp"]"#.to_owned(),
        )]));
        let message = json!({
            "request_id": 124,
            "error": "error running command"
        });

        let Some(PlayerEvent::Diagnostic(diagnostic)) =
            handle_command_response(&message, &pending, 7)
        else {
            panic!("a filter rejection must degrade to a diagnostic");
        };
        assert!(diagnostic.contains("request=124"));
        assert!(diagnostic.contains("lowpass@ytui_lp"));
        assert!(pending.lock().expect("pending commands").is_empty());
    }
}
