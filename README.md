# ytui 🎧 [![author/maintainer](https://img.shields.io/badge/by-itsmenewbie03-00bcd4.svg?logo=github&labelColor=181717&longCache=true&style=flat-square)](https://itsmenewbie03.github.io/)

**ytui** is a keyboard-driven YouTube Music client that keeps browsing, search, and playback inside your terminal.

Like this project? **Leave a star**! ⭐⭐⭐⭐⭐

> [!NOTE]
> ytui is under active development and is not affiliated with YouTube or Google.

## ✨ Features

- Browse YouTube Music home shelves
- Sign in with a browser cookie for personalized account data
- Search for songs, videos, albums, artists, and playlists
- Play read-only playlists end to end, then hand off to Automix
- Build interactive Up Next queues from YouTube Music Automix
- Play the highest-quality available audio stream through `mpv`
- Pause, seek, and move through the current queue
- Visualize playback with audio-reactive spectrum bars
- Control playback from desktop media keys and MPRIS clients
- See playback progress, duration, views, and likes at a glance
- Navigate with Vim-style keys or arrow keys
- Copy playback diagnostics with an available system clipboard tool
- Automatically skip selected community-reported segments with SponsorBlock
- Blend queued tracks with beat-matched Automix transitions (BPM and beat-grid analysis, tempo glide, EQ bass swap)
- Opt into experimental stemmed transitions that separate just the outgoing overlap for cleaner vocal handoffs
- Follow syllable-synced, line-synced, or plain lyrics in the full player

The full player includes tabs for lyrics, the queue, comments, and related tracks. Lyrics and the queue are ready today; comments and related tracks are friendly placeholders for what comes next.

## 🗺️ Planned Features

- **Mouse support:** enable clicking tabs, controls, navigation items, and tracks while preserving the keyboard-first workflow.

## ⚙️ Requirements

You must have the following available on your system:

- Linux with PipeWire
- A recent [Rust toolchain](https://www.rust-lang.org/tools/install) with Cargo
- [`mpv`](https://mpv.io/) on your `PATH`
- A [Nerd Font](https://www.nerdfonts.com/) for the transport icons
- An internet connection

Building requires the PipeWire and ALSA development files (`pipewire` and `alsa-lib` on Arch Linux, or `libpipewire-0.3-dev` and `libasound2-dev` on Debian and Ubuntu). CPAL pulls in the ALSA backend on Linux even though ytui only opens the PipeWire host.

On x86-64, vocal-presence analysis uses a bundled ONNX Runtime binary that requires AVX2. ytui detects CPUs without AVX2 and safely skips only vocal analysis; playback and the rest of Automix continue to work.

Clipboard support is optional. Install `wl-copy`, `xclip`, or `xsel` if you want to copy playback diagnostics from the app.

On Linux desktops, ytui automatically publishes playback metadata and controls over MPRIS when a D-Bus session is available. This supports media keys, lock-screen controls, `playerctl`, Waybar, KDE, and GNOME without an mpv plugin, including the current track's artwork.

## 🛠️ Setup

### ⚡ Quick Install

Install a prebuilt Linux binary in one line (installs to `~/.local/bin`):

```shell
curl -fsSL https://raw.githubusercontent.com/itsmenewbie03/ytui/main/install.sh | bash
```

The installer downloads the latest release from GitHub, verifies its checksum, and adds a PATH hint if needed. Pass a version tag to install a specific release, or a `--prefix` to pick the destination:

```shell
curl -fsSL https://raw.githubusercontent.com/itsmenewbie03/ytui/main/install.sh | bash -s v0.1.0 --prefix ~/bin
```

### 🔨 Building from Source

Clone the repository and enter the project directory:

```shell
git clone https://github.com/itsmenewbie03/ytui.git
cd ytui
```

ytui does not need an account, API key, or configuration file to get started.

## 🔨 Building

Build an optimized binary with Cargo:

```shell
cargo build --release
```

The binary will be available at `target/release/ytui`.

## 🚀 Running

Launch ytui directly from the repository:

```shell
cargo run --release
```

Or install it locally and run it from your shell:

```shell
cargo install --path .
ytui
```

Once it opens, choose a home item or press `/`, type a search, and press `Enter` to start listening.

### 🧰 Playback logs

ytui writes one log per session under `~/.cache/ytui/logs/playback-<pid>.log`. Logs always include mpv lifecycle messages, stderr warnings, and command failures with the exact request ID and JSON that failed. Automix decisions are also recorded with a `mix` prefix: the plan, deck arming, the start offset, stem use, handoff, finish, and abort reasons. Playback errors print the log path. Older logs are pruned after seven days, and signed stream URLs are redacted.

Set `YTUI_PLAYBACK_TRACE=1` before launching to record every mpv command and response, including the per-tick filter traffic. It is intentionally off by default because the UI tick rate can produce many commands.

## 🔐 Optional Sign-In

Open **Settings**, select **YouTube Music Account**, and press `Enter` to import a Netscape-format `cookies.txt` file. The recommended export flow follows [yt-dlp's YouTube guidance](https://github.com/yt-dlp/yt-dlp/wiki/Extractors#exporting-youtube-cookies):

1. Install [`cookies.txt`](https://addons.mozilla.org/en-US/firefox/addon/cookies-txt/) for Firefox or [`Get cookies.txt LOCALLY`](https://chromewebstore.google.com/detail/get-cookiestxt-locally/cclelndahbckbenkjhflpdbgdldlbecc) for Chromium. Allow the extension in private windows.
2. Open exactly one private window and tab, then sign into YouTube.
3. In that same tab, visit `https://www.youtube.com/robots.txt`.
4. Export only `youtube.com` cookies in Netscape format, then immediately close the private window and do not reuse that session.
5. Enter the exported file path in ytui. Paths beginning with `~/` are supported.

ytui keeps only cookies applicable to `music.youtube.com`, validates the account, and saves the resulting cookie header to `$XDG_CONFIG_HOME/ytui/credentials` with owner-only permissions on Unix. Delete the exported `cookies.txt` afterward. Press `c` on the account setting if you need the previous raw `Cookie` request-header fallback.

Treat both files like passwords: the cookies grant access to your YouTube account. Press `d` on the account setting to remove the local credential and return to an anonymous session. Be careful with similarly named browser extensions: yt-dlp specifically warns against the old **Get cookies.txt** extension, which was reported as malware.

### 🎥 Optional Watch History Sync

When signed in, open **Settings**, move to **Playback**, and toggle **Sync watch history** (`h` / `l` / `Enter`) to report plays to your YouTube Music account. This keeps your watch history and personalized recommendations in sync. It is off by default, and playback otherwise remains anonymous.

### ⏭️ Optional SponsorBlock Skipping

Open **Settings**, select **SponsorBlock** under **Playback**, and enable the segment categories you want ytui to skip automatically. Every category is off by default. When at least one category is enabled, playback sends the current YouTube video ID to the public [SponsorBlock](https://sponsor.ajay.app/) service; YouTube account cookies are never included.

### 🎚️ Optional Beat-Matched Transitions

Automix can blend the current track into the next one instead of cutting at the track boundary. Open **Settings**, move to **Playback**, enable **Automix (beat-matched transitions)**, then use `h` / `l` / `Enter` to choose a 4, 8, 16, or 32 bar blend and toggle the bass swap.

When enabled, ytui prepares the next queued track on a second `mpv` deck, analyses tempo, beat grids, arrangement energy, bass energy, and vocal activity, then caches the result under `~/.cache/ytui/mix/`. Beat-matched transitions start on an outgoing phrase boundary, align the incoming drop inside the overlap, time the bass handoff from the tracks' low-frequency structure, and glide the incoming deck back to its native tempo afterward. Tempo matching stays within a ±8% deck-speed range; pairs outside that range remain at native speed and use a filtered DJ handoff instead. Half/double-time matches require stable bar structure and are identified explicitly in the player. If a trustworthy beat grid is unavailable, ytui uses a plain equal-power crossfade. Analysis is local; nothing is uploaded.

Automix also avoids stacking two lead vocals. Analysis estimates a vocal-presence curve for each track with the [Open-Unmix](https://github.com/sigsep/open-unmix-pytorch) UMX-HQ int8 ONNX model (the export distributed with BitChord), and when both tracks are predicted to be singing through the overlap, the outgoing track is low-passed while the incoming track is high-passed through the clash. This detects vocal activity for transition planning; on its own it does not render separate stems.

For cleaner handoffs, **Stemmed transitions (experimental)** can replace the outgoing overlap with a separated instrumental. It is off by default and only engages when **Avoid overlapping vocals** is also enabled and a vocal clash is measured. ytui separates just the outgoing overlap with [Ultimate Vocal Remover](https://github.com/Anjok07/ultimatevocalremovergui)'s MDX-Net model `UVR-MDX-NET-Inst_HQ_5.onnx`, runs CPU inference with two threads, and caches a pre-rendered outgoing transition clip under `~/.cache/ytui/stems/`. The model is downloaded once to `~/.cache/ytui/models/` (about 59 MB) from UVR's public model repository and verified against a pinned SHA-256 checksum. Only the overlap region is processed; the rest of the outgoing track plays normally. If the model download, decoding, separation, clip loading, synchronization, or playback fails, the transition falls back to standard Automix and the normal streaming decks stay authoritative.

The UVR-MDX-Net models are distributed by Ultimate Vocal Remover under the MIT license. ytui credits UVR and its developers and uses the model as a separate, unmodified work; see [Ultimate Vocal Remover](https://github.com/Anjok07/ultimatevocalremovergui) and its third-party application notice for details.

The prebuilt ONNX Runtime used on x86-64 requires AVX2. On an older CPU, or if a model is otherwise unavailable (for example, while offline on first use), ytui skips vocal analysis and stemmed transitions and continues with tempo, beat-grid, energy, and bass analysis. Automix then blends without vocal-clash filtering. The vocal-activity model is downloaded once to `~/.cache/ytui/models/` (about 9 MB); toggle **Avoid overlapping vocals** in **Settings → Playback** to disable it.

### 🎤 Lyrics

When a track starts, ytui searches [BiniLyrics](https://lyrics-api.binimum.org/), [Lyrics+](https://lyricsplus.prjktla.my.id), [Unison](https://unison.boidu.dev/), [SimpMusic](https://lyrics.simpmusic.org/), [LRCLIB](https://lrclib.net/), and [Luna](https://music.douyin.com/) using its title, artist, and any available album and duration metadata; Unison is also queried by the current YouTube video ID for exact matches, and SimpMusic is queried only by that video ID.

Upload noise is stripped before searching, so titles like `GIMS - Est-ce que tu m'aimes ? (Clip officiel)` are matched as `Est-ce que tu m'aimes ?`. When LRCLIB's exact-match lookup misses, its fuzzy search is used to find the closest track. Lyrics+ aggregates Apple Music, QQ Music, Musixmatch, and Spotify, so most word-synced lyrics come from there; it has no fixed host, so ytui tries each mirror in turn. SimpMusic contributes community-submitted word-synced lyrics keyed to the exact video, including overlapping vocal timing. Luna contributes word-synced KRC timings, especially for Chinese and Korean tracks; because its catalog includes many covers and karaoke uploads, candidates must match the artist and duration closely. YouTube account cookies are never sent to any of these services. The Lyrics tab prefers syllable-synced lyrics, then line-synced lyrics, and finally plain text; songwriter and provider attribution appears after the lyrics when available. Press `r` on the Lyrics tab to retry the search for the current track.

### 🎶 Playlist Playback

Selecting a playlist starts it from its first track, exactly like YouTube Music Web. Playlists are read-only: ytui loads the full track list (including paginated playlists), plays tracks in order, and shows the remaining tracks in the Up Next queue. When the playlist's final track ends, an Automix seeded from that last track keeps the music going.

Playlists can be opened from a **Home** shelf or a **Search** result. Mix cards such as **Listen Again** keep their web behavior: pressing `Enter` starts the featured track immediately with its generated mix queue.

## ⌨️ Controls

### 🧭 Navigation

| Key | Action |
| --- | --- |
| `j` / `k` or `Down` / `Up` | Move through navigation and lists |
| `h` / `l` or `Left` / `Right` | Change shelf, tab, or focus |
| `Enter` | Open a section or play the selected item |
| `/` | Open search input |
| `Esc` | Cancel input, return to navigation, or leave the player |
| `P` | Open or close the full player |
| `q` | Quit |

In Settings, use `j` / `k` to select an option, `h` / `l` to change it, `Enter` to open the selected option, `c` to paste a raw cookie header, and `d` to remove a saved account cookie. In the **Playback** section, `h` / `l` / `Enter` toggle watch history sync, the compact mini-player layout, and the Automix transition options. Inside SponsorBlock settings, use `j` / `k` to select a category and `Space` / `Enter` to toggle it. The standard mini player also collapses automatically when the terminal becomes narrow.

### 🎵 Playback

| Key | Action |
| --- | --- |
| `Space` | Pause or resume |
| `[` / `]` | Seek backward or forward 10 seconds |
| `p` / `n` | Play the previous or next queue item |
| `c` | Copy the current song's YouTube link |
| `r` | Refresh lyrics on the Lyrics tab |
| `h` / `l`, `Tab` / `Shift+Tab` | Change full-player tab |

### 🔀 Up Next

| Key | Action |
| --- | --- |
| `j` / `k` or `Down` / `Up` | Select an upcoming song |
| `N` | Play the selected song next |
| `v` | Enter or leave move mode |
| `j` / `k` or `Down` / `Up` in move mode | Move the selected song up or down |
| `Enter` | Play the selected song, or leave move mode |

Move mode only reorders songs you have not played yet: the current song and anything before it stay put. Reordering applies immediately, and the new order sticks. In move mode, the status line turns into a `MOVE MODE` hint, and `v`, `Enter`, or `Esc` leaves the mode and keeps your changes. The queue reorders only for the current session; ytui never rewrites a YouTube Music playlist on your behalf.

## 🧪 Development

Run the standard checks before sending a change:

```shell
cargo fmt --check
cargo check --all-targets
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
```

The live stream compatibility test is ignored by default because it needs network access and a working `mpv` installation. Run it explicitly with:

```shell
cargo test --test client_streams -- --ignored --nocapture
```

The MPRIS smoke test needs `dbus-run-session` and `playerctl`:

```shell
dbus-run-session -- cargo test registers_with_a_session_bus -- --ignored --nocapture
```

## 🔌 How It Works

ytui uses [`innertube-rs`](https://crates.io/crates/innertube-rs) to load YouTube Music data and resolve audio streams. Playback runs in a managed `mpv` process controlled through its JSON IPC socket, while [Ratatui](https://ratatui.rs/) and Crossterm power the terminal interface. CPAL captures the active PipeWire sink and `rustfft` turns its PCM samples into the player spectrum. A native MPRIS service bridges desktop media controls into the same playback state and command loop.

## 🤝 Contributing

Have an improvement in mind? [Open a pull request](https://github.com/itsmenewbie03/ytui/pulls). I welcome thoughtful fixes and features, and I will be glad to review them.

## 🐛 Issues

Found a bug or rough edge that has not already been reported? [Open an issue](https://github.com/itsmenewbie03/ytui/issues/new) and share what happened. Thanks for helping make ytui better!
