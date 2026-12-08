mod model;
mod mpris;
mod ui;

use self::model::{
    Focus, HomeEntry, HomeShelf, Notification, PlaybackState, PlaybackStatus, PlaybackTrack,
    QueueShift, Screen, SearchItem, home_shelves, search_items,
};
use self::mpris::{MprisCommand, MprisService, MprisSnapshot};
use crate::config::{Config, Credentials, MiniPlayerLayout, SponsorBlockCategory};
use crate::lyrics::{Lyrics, LyricsClient, LyricsFetchError, LyricsTrack};
use crate::player::{MpvPlayer, PlayerEvent, copy_to_clipboard};
use crate::scraper::ytmusic::{
    AccountIdentity, AudioStreamInfo, PlaylistPlayback, UpNextQueue, YTMusic, YTMusicHomeFeed,
    YTMusicSearchResults,
};
use crate::soundproof::{
    AiDetectionPolicy, ArtistAssessment, ArtistStatus, LiveState, SoundProofLive, SoundProofLoader,
    SoundProofState, VoteSide, VoteTarget,
};
use crate::sponsorblock::{Segment, SponsorBlockClient, skip_target};
use color_eyre::eyre::{Context, Result};
use crossterm::{
    event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind},
    execute,
};
use ratatui::{DefaultTerminal, style::Color, widgets::ListState};
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};
use tokio::runtime::Runtime;

const NAV_ITEMS: [&str; 3] = ["Home", "Search", "Settings"];
const PLAYER_TABS: [&str; 4] = ["Lyrics", "Up Next", "Comments", "Related"];
const SPINNER_FRAMES: [&str; 8] = ["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"];
const WATCH_REPORT_INTERVAL: Duration = Duration::from_secs(10);
const AUTO_SKIP_TIMEOUT: Duration = Duration::from_secs(5);
const AUTO_SKIP_REPEAT_GUARD: Duration = Duration::from_secs(2);
const DEFAULT_ACCENT: usize = 10;
const SETTINGS_ACCENT_ROW: usize = 0;
const SETTINGS_ACCOUNT_ROW: usize = 1;
const SETTINGS_SPONSORBLOCK_ROW: usize = 2;
const SETTINGS_WATCH_HISTORY_ROW: usize = 3;
const SETTINGS_MINI_PLAYER_ROW: usize = 4;
const SETTINGS_SOUNDPROOF_ENABLED_ROW: usize = 5;
const SETTINGS_SOUNDPROOF_SKIP_ROW: usize = 6;
const SETTINGS_ROW_MAX: usize = SETTINGS_SOUNDPROOF_SKIP_ROW;
const ACCENT_COLORS: [AccentColor; 14] = [
    AccentColor::new("Rosewater", 0xf5, 0xe0, 0xdc),
    AccentColor::new("Flamingo", 0xf2, 0xcd, 0xcd),
    AccentColor::new("Pink", 0xf5, 0xc2, 0xe7),
    AccentColor::new("Mauve", 0xcb, 0xa6, 0xf7),
    AccentColor::new("Red", 0xf3, 0x8b, 0xa8),
    AccentColor::new("Maroon", 0xeb, 0xa0, 0xac),
    AccentColor::new("Peach", 0xfa, 0xb3, 0x87),
    AccentColor::new("Yellow", 0xf9, 0xe2, 0xaf),
    AccentColor::new("Green", 0xa6, 0xe3, 0xa1),
    AccentColor::new("Teal", 0x94, 0xe2, 0xd5),
    AccentColor::new("Sky", 0x89, 0xdc, 0xeb),
    AccentColor::new("Sapphire", 0x74, 0xc7, 0xec),
    AccentColor::new("Blue", 0x89, 0xb4, 0xfa),
    AccentColor::new("Lavender", 0xb4, 0xbe, 0xfe),
];
type PlayRequestResult = innertube_rs::error::Result<AudioStreamInfo>;
type UpNextRequestResult = innertube_rs::error::Result<UpNextQueue>;
type PlaylistRequestResult = innertube_rs::error::Result<PlaylistPlayback>;
type SearchRequestResult = innertube_rs::error::Result<YTMusicSearchResults>;
type InitRequestResult = innertube_rs::error::Result<(YTMusic, Option<AccountIdentity>)>;
type AuthRequestResult = innertube_rs::error::Result<(YTMusic, AccountIdentity, Credentials)>;
type SponsorBlockRequestResult = (String, Vec<String>, Result<Vec<Segment>, String>);
type LyricsRequestResult = (String, Result<Option<Lyrics>, LyricsFetchError>);

#[derive(Clone, Copy)]
struct AccentColor {
    name: &'static str,
    red: u8,
    green: u8,
    blue: u8,
}

impl AccentColor {
    const fn new(name: &'static str, red: u8, green: u8, blue: u8) -> Self {
        Self {
            name,
            red,
            green,
            blue,
        }
    }

    const fn color(self) -> Color {
        Color::Rgb(self.red, self.green, self.blue)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CookieInputKind {
    NetscapeFile,
    Header,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    Overview,
    SponsorBlock,
}

struct AutoSkipAttempt {
    target: f64,
    started_at: Instant,
}

#[derive(Clone, Copy)]
enum UpNextLoadMode {
    Replace,
    Append,
}

pub fn run() -> Result<()> {
    let runtime = Runtime::new().wrap_err("failed to create async runtime")?;
    let mpris = MprisService::start();
    let (config, config_warning) = match Config::load() {
        Ok(config) => (config, None),
        Err(error) => (Config::default(), Some(error)),
    };
    let (credentials, credentials_warning) = match Credentials::load() {
        Ok(credentials) => (credentials, None),
        Err(error) => (None, Some(error)),
    };
    let has_credentials = credentials.is_some();
    let cookie = credentials.map(|credentials| credentials.cookie().to_owned());
    let (init_sender, init_receiver) = mpsc::channel();
    runtime.spawn(async move {
        let _ = init_sender.send(initialize_client(cookie).await);
    });

    let warning = [config_warning, credentials_warning]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("; ");
    let sponsorblock = SponsorBlockClient::new().ok();
    let mut app = App::new(
        runtime,
        mpris,
        init_receiver,
        config,
        has_credentials,
        (!warning.is_empty()).then_some(warning),
        sponsorblock,
    );
    execute!(std::io::stdout(), EnableBracketedPaste)?;
    let run_result = ratatui::run(|terminal| app.run(terminal));
    let paste_result = execute!(std::io::stdout(), DisableBracketedPaste);
    run_result?;
    paste_result?;
    Ok(())
}

async fn initialize_client(cookie: Option<String>) -> InitRequestResult {
    let authenticated = cookie.is_some();
    let ytmusic = YTMusic::new(cookie).await?;
    let identity = if authenticated {
        Some(ytmusic.account_identity().await?)
    } else {
        None
    };
    Ok((ytmusic, identity))
}

struct App {
    nav: ListState,
    focus: Focus,
    screen: Screen,
    player_tab: usize,
    mpris: MprisService,
    last_mpris_snapshot: Option<MprisSnapshot>,
    runtime: Runtime,
    config: Config,
    ytmusic: Option<YTMusic>,
    init_receiver: Option<Receiver<InitRequestResult>>,
    init_with_cookie: bool,
    auth_receiver: Option<Receiver<AuthRequestResult>>,
    cookie_input: Option<String>,
    cookie_input_kind: CookieInputKind,
    has_credentials: bool,
    account_identity: Option<AccountIdentity>,
    home_receiver: Option<Receiver<innertube_rs::error::Result<YTMusicHomeFeed>>>,
    home_shelves: Vec<HomeShelf>,
    home_shelf: usize,
    home_state: ListState,
    home_error: Option<String>,
    play_receiver: Option<Receiver<PlayRequestResult>>,
    lyrics_client: Option<LyricsClient>,
    lyrics_receiver: Option<Receiver<LyricsRequestResult>>,
    lyrics: Option<Lyrics>,
    lyrics_loading: bool,
    lyrics_error: Option<String>,
    lyrics_scroll: usize,
    up_next_receiver: Option<Receiver<UpNextRequestResult>>,
    up_next_mode: UpNextLoadMode,
    playlist_receiver: Option<Receiver<PlaylistRequestResult>>,
    up_next_state: ListState,
    up_next_move: bool,
    pause_on_load: bool,
    pending_pause: Option<bool>,
    player: Option<MpvPlayer>,
    playback: PlaybackState,
    notification: Option<Notification>,
    quit_confirmation: bool,
    search_query: String,
    search_editing: bool,
    search_items: Vec<SearchItem>,
    search_state: ListState,
    search_complete: bool,
    search_error: Option<String>,
    search_receiver: Option<Receiver<SearchRequestResult>>,
    settings_state: ListState,
    settings_row: usize,
    settings_page: SettingsPage,
    sponsorblock_state: ListState,
    sponsorblock: Option<SponsorBlockClient>,
    sponsorblock_receiver: Option<Receiver<SponsorBlockRequestResult>>,
    sponsorblock_video_id: Option<String>,
    sponsorblock_segments: Vec<Segment>,
    pending_auto_skip: Option<AutoSkipAttempt>,
    recent_auto_skip: Option<AutoSkipAttempt>,
    soundproof_loader: SoundProofLoader,
    soundproof_state: SoundProofState,
    soundproof_assessment: ArtistAssessment,
    soundproof_assessed_track: Option<String>,
    soundproof_live: SoundProofLive,
    animation_started: Instant,
    last_watch_report: Option<Instant>,
}

fn playback_track(track: crate::scraper::ytmusic::UpNextTrack) -> PlaybackTrack {
    PlaybackTrack {
        video_id: track.video_id,
        title: track.title,
        artist: track.artist,
        album: track.album,
        art_url: track.art_url,
        duration: track.duration,
        views: None,
        likes: None,
    }
}

fn parse_track_duration(duration: &str) -> Option<u64> {
    duration.split(':').try_fold(0_u64, |total, part| {
        total.checked_mul(60)?.checked_add(part.parse().ok()?)
    })
}

fn watch_url(video_id: &str) -> String {
    format!("https://www.youtube.com/watch?v={video_id}")
}

fn append_automix(queue: &mut Vec<PlaybackTrack>, automix: UpNextQueue) {
    queue.extend(
        automix
            .tracks
            .into_iter()
            .skip(automix.current_index.saturating_add(1))
            .map(playback_track),
    );
}

fn queue_navigation_stays_stopped(status: &PlaybackStatus) -> bool {
    matches!(status, PlaybackStatus::Stopped | PlaybackStatus::Error)
}

impl App {
    fn new(
        runtime: Runtime,
        mpris: MprisService,
        init_receiver: Receiver<InitRequestResult>,
        config: Config,
        has_credentials: bool,
        config_warning: Option<String>,
        sponsorblock: Option<SponsorBlockClient>,
    ) -> Self {
        let mut nav = ListState::default();
        nav.select(Some(0));
        let accent_index = ACCENT_COLORS
            .iter()
            .position(|accent| accent.name.eq_ignore_ascii_case(&config.accent));
        let mut config_warning = config_warning;
        if accent_index.is_none() && config_warning.is_none() {
            config_warning = Some(format!("unknown accent color: {}", config.accent));
        }
        let mut settings_state = ListState::default();
        settings_state.select(Some(accent_index.unwrap_or(DEFAULT_ACCENT)));
        let mut sponsorblock_state = ListState::default();
        sponsorblock_state.select(Some(0));

        Self {
            nav,
            focus: Focus::Nav,
            screen: Screen::Main,
            player_tab: 0,
            mpris,
            last_mpris_snapshot: None,
            runtime,
            config,
            ytmusic: None,
            init_receiver: Some(init_receiver),
            init_with_cookie: has_credentials,
            auth_receiver: None,
            cookie_input: None,
            cookie_input_kind: CookieInputKind::NetscapeFile,
            has_credentials,
            account_identity: None,
            home_receiver: None,
            home_shelves: Vec::new(),
            home_shelf: 0,
            home_state: ListState::default(),
            home_error: None,
            play_receiver: None,
            lyrics_client: LyricsClient::new().ok(),
            lyrics_receiver: None,
            lyrics: None,
            lyrics_loading: false,
            lyrics_error: None,
            lyrics_scroll: 0,
            up_next_receiver: None,
            up_next_mode: UpNextLoadMode::Replace,
            playlist_receiver: None,
            up_next_state: ListState::default(),
            up_next_move: false,
            pause_on_load: false,
            pending_pause: None,
            player: None,
            playback: PlaybackState::default(),
            notification: config_warning
                .map(|error| Notification::warning("Config not loaded", error)),
            quit_confirmation: false,
            search_query: String::new(),
            search_editing: false,
            search_items: Vec::new(),
            search_state: ListState::default(),
            search_complete: false,
            search_error: None,
            search_receiver: None,
            settings_state,
            settings_row: 0,
            settings_page: SettingsPage::Overview,
            sponsorblock_state,
            sponsorblock,
            sponsorblock_receiver: None,
            sponsorblock_video_id: None,
            sponsorblock_segments: Vec::new(),
            pending_auto_skip: None,
            recent_auto_skip: None,
            soundproof_loader: SoundProofLoader::new(),
            soundproof_state: SoundProofState::default(),
            soundproof_assessment: ArtistAssessment::unavailable(),
            soundproof_assessed_track: None,
            soundproof_live: SoundProofLive::new(),
            animation_started: Instant::now(),
            last_watch_report: None,
        }
    }

    fn run(&mut self, terminal: &mut DefaultTerminal) -> std::io::Result<()> {
        loop {
            self.poll_initialization();
            self.poll_authentication();
            self.poll_home();
            self.poll_search();
            self.poll_play_request();
            self.poll_lyrics();
            self.poll_sponsorblock();
            self.poll_soundproof();
            self.poll_playlist();
            self.poll_up_next();
            self.poll_player_events();
            self.expire_auto_skip_attempt();
            self.poll_watch_report();
            if self.poll_mpris_commands() {
                self.finalize_watch_report();
                return Ok(());
            }
            self.publish_mpris();
            self.expire_notification();
            terminal.draw(|frame| self.render(frame))?;

            if event::poll(Duration::from_millis(100))? {
                let event = event::read()?;
                if let Event::Paste(text) = &event
                    && self.cookie_input.is_some()
                {
                    self.append_cookie_input(text);
                    continue;
                }
                let Event::Key(key) = event else { continue };
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if self.quit_confirmation {
                    match key.code {
                        KeyCode::Char('q') | KeyCode::Enter | KeyCode::Char('y') => {
                            self.finalize_watch_report();
                            return Ok(());
                        }
                        KeyCode::Esc | KeyCode::Char('n') => self.quit_confirmation = false,
                        _ => {}
                    }
                } else if self.cookie_input.is_some() {
                    match key.code {
                        KeyCode::Enter => self.submit_cookie(),
                        KeyCode::Esc => self.cookie_input = None,
                        KeyCode::Backspace => {
                            if let Some(input) = &mut self.cookie_input {
                                input.pop();
                            }
                        }
                        KeyCode::Char(character) => {
                            if let Some(input) = &mut self.cookie_input
                                && input.len() + character.len_utf8() <= 16 * 1024
                            {
                                input.push(character);
                            }
                        }
                        _ => {}
                    }
                } else if self.search_editing {
                    match key.code {
                        KeyCode::Enter => self.submit_search(),
                        KeyCode::Esc => self.search_editing = false,
                        KeyCode::Backspace => {
                            self.search_query.pop();
                        }
                        KeyCode::Char(character) => self.search_query.push(character),
                        _ => {}
                    }
                } else if self.screen == Screen::Player {
                    if self.up_next_move
                        && self.player_tab == 1
                        && self.handle_up_next_move_key(key.code)
                    {
                        continue;
                    }
                    match key.code {
                        KeyCode::Char('q') => self.quit_confirmation = true,
                        KeyCode::Esc | KeyCode::Char('P') => {
                            self.screen = Screen::Main;
                            self.up_next_move = false;
                        }
                        KeyCode::Char('c') => self.copy_current_track_url(),
                        KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
                            self.previous_player_tab();
                        }
                        KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                            self.next_player_tab();
                        }
                        KeyCode::Up | KeyCode::Char('k') if self.player_tab == 1 => {
                            self.previous_up_next();
                        }
                        KeyCode::Up | KeyCode::Char('k') if self.player_tab == 0 => {
                            self.lyrics_scroll = self.lyrics_scroll.saturating_sub(1);
                        }
                        KeyCode::Down | KeyCode::Char('j') if self.player_tab == 1 => {
                            self.next_up_next();
                        }
                        KeyCode::Down | KeyCode::Char('j') if self.player_tab == 0 => {
                            let last = self.lyrics.as_ref().map_or(0, |lyrics| {
                                lyrics
                                    .lines
                                    .len()
                                    .saturating_add(lyrics.footer_line_count())
                                    .saturating_sub(1)
                            });
                            self.lyrics_scroll = (self.lyrics_scroll + 1).min(last);
                        }
                        KeyCode::Char('r') if self.player_tab == 0 => self.refresh_lyrics(),
                        KeyCode::Enter if self.player_tab == 1 => self.play_selected_up_next(),
                        KeyCode::Char('v') if self.player_tab == 1 => {
                            self.toggle_up_next_move_mode();
                        }
                        KeyCode::Char('N') if self.player_tab == 1 => self.play_next_upcoming(),
                        KeyCode::Char('H') => self.vote_soundproof(VoteSide::Human),
                        KeyCode::Char('A') => self.vote_soundproof(VoteSide::Ai),
                        KeyCode::Char('R') => self.reload_soundproof_live_status(),
                        KeyCode::Char(' ') => self.toggle_pause(),
                        KeyCode::Char('[') => self.seek(-10.0),
                        KeyCode::Char(']') => self.seek(10.0),
                        KeyCode::Char('n') => self.next_track(),
                        KeyCode::Char('p') => self.previous_track(),
                        _ => {}
                    }
                } else if key.code == KeyCode::Char('P') {
                    self.screen = Screen::Player;
                } else if self.focus == Focus::Content
                    && self.is_settings()
                    && self.settings_page == SettingsPage::SponsorBlock
                {
                    match key.code {
                        KeyCode::Char('q') => self.quit_confirmation = true,
                        KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') => {
                            self.settings_page = SettingsPage::Overview;
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            let selected = self.sponsorblock_state.selected().unwrap_or_default();
                            self.sponsorblock_state
                                .select(Some(selected.saturating_sub(1)));
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            let selected = self.sponsorblock_state.selected().unwrap_or_default();
                            self.sponsorblock_state.select(Some(
                                (selected + 1).min(SponsorBlockCategory::ALL.len() - 1),
                            ));
                        }
                        KeyCode::Enter
                        | KeyCode::Char(' ')
                        | KeyCode::Right
                        | KeyCode::Char('l') => self.toggle_sponsorblock_category(),
                        _ => {}
                    }
                } else if key.code == KeyCode::Char(' ') {
                    self.toggle_pause();
                } else if key.code == KeyCode::Char('[') {
                    self.seek(-10.0);
                } else if key.code == KeyCode::Char(']') {
                    self.seek(10.0);
                } else if key.code == KeyCode::Char('n') {
                    self.next_track();
                } else if key.code == KeyCode::Char('p') {
                    self.previous_track();
                } else if key.code == KeyCode::Char('c')
                    && !(self.focus == Focus::Content && self.is_settings())
                {
                    self.copy_current_track_url();
                } else if key.code == KeyCode::Char('/') {
                    self.nav.select(Some(1));
                    self.focus = Focus::Content;
                    self.search_editing = true;
                } else if self.focus == Focus::Content {
                    match key.code {
                        KeyCode::Char('q') => self.quit_confirmation = true,
                        KeyCode::Esc => self.focus = Focus::Nav,
                        KeyCode::Left | KeyCode::Char('h') if self.is_home_list() => {
                            self.previous_home_shelf();
                        }
                        KeyCode::Right | KeyCode::Char('l') if self.is_home_list() => {
                            self.next_home_shelf();
                        }
                        KeyCode::Left | KeyCode::Char('h') if self.is_settings() => {
                            if self.settings_row == SETTINGS_ACCENT_ROW {
                                self.previous_accent();
                            } else if self.settings_row == SETTINGS_WATCH_HISTORY_ROW {
                                self.toggle_watch_history();
                            } else if self.settings_row == SETTINGS_MINI_PLAYER_ROW {
                                self.toggle_mini_player_layout();
                            } else if self.settings_row == SETTINGS_SOUNDPROOF_ENABLED_ROW {
                                self.toggle_soundproof_enabled();
                            } else if self.settings_row == SETTINGS_SOUNDPROOF_SKIP_ROW {
                                self.toggle_soundproof_auto_skip();
                            } else {
                                self.focus = Focus::Nav;
                            }
                        }
                        KeyCode::Right | KeyCode::Char('l')
                            if self.is_settings() && self.settings_row == SETTINGS_ACCENT_ROW =>
                        {
                            self.next_accent();
                        }
                        KeyCode::Right | KeyCode::Char('l')
                            if self.is_settings()
                                && self.settings_row == SETTINGS_WATCH_HISTORY_ROW =>
                        {
                            self.toggle_watch_history();
                        }
                        KeyCode::Right | KeyCode::Char('l')
                            if self.is_settings()
                                && self.settings_row == SETTINGS_MINI_PLAYER_ROW =>
                        {
                            self.toggle_mini_player_layout();
                        }
                        KeyCode::Right | KeyCode::Char('l')
                            if self.is_settings()
                                && self.settings_row == SETTINGS_SPONSORBLOCK_ROW =>
                        {
                            self.settings_page = SettingsPage::SponsorBlock;
                        }
                        KeyCode::Right | KeyCode::Char('l')
                            if self.is_settings()
                                && self.settings_row == SETTINGS_SOUNDPROOF_ENABLED_ROW =>
                        {
                            self.toggle_soundproof_enabled();
                        }
                        KeyCode::Left | KeyCode::Char('h')
                            if self.is_settings()
                                && self.settings_row == SETTINGS_SOUNDPROOF_ENABLED_ROW =>
                        {
                            self.toggle_soundproof_enabled();
                        }
                        KeyCode::Right | KeyCode::Char('l')
                            if self.is_settings()
                                && self.settings_row == SETTINGS_SOUNDPROOF_SKIP_ROW =>
                        {
                            self.toggle_soundproof_auto_skip();
                        }
                        KeyCode::Left | KeyCode::Char('h')
                            if self.is_settings()
                                && self.settings_row == SETTINGS_SOUNDPROOF_SKIP_ROW =>
                        {
                            self.toggle_soundproof_auto_skip();
                        }
                        KeyCode::Left | KeyCode::Char('h') => self.focus = Focus::Nav,
                        KeyCode::Up | KeyCode::Char('k') if self.is_home_list() => {
                            self.previous_home();
                        }
                        KeyCode::Down | KeyCode::Char('j') if self.is_home_list() => {
                            self.next_home();
                        }
                        KeyCode::Up | KeyCode::Char('k') if self.is_search_list() => {
                            self.previous_search();
                        }
                        KeyCode::Up | KeyCode::Char('k') if self.is_settings() => {
                            self.settings_row = self.settings_row.saturating_sub(1);
                        }
                        KeyCode::Down | KeyCode::Char('j') if self.is_search_list() => {
                            self.next_search();
                        }
                        KeyCode::Down | KeyCode::Char('j') if self.is_settings() => {
                            self.settings_row = (self.settings_row + 1).min(SETTINGS_ROW_MAX);
                        }
                        KeyCode::Enter if self.is_home_list() => self.select_home_item(),
                        KeyCode::Enter if self.is_search_list() => self.select_search_item(),
                        KeyCode::Enter
                            if self.is_settings() && self.settings_row == SETTINGS_ACCOUNT_ROW =>
                        {
                            self.open_cookie_input(CookieInputKind::NetscapeFile);
                        }
                        KeyCode::Enter
                            if self.is_settings()
                                && self.settings_row == SETTINGS_WATCH_HISTORY_ROW =>
                        {
                            self.toggle_watch_history();
                        }
                        KeyCode::Enter
                            if self.is_settings()
                                && self.settings_row == SETTINGS_MINI_PLAYER_ROW =>
                        {
                            self.toggle_mini_player_layout();
                        }
                        KeyCode::Enter
                            if self.is_settings()
                                && self.settings_row == SETTINGS_SOUNDPROOF_ENABLED_ROW =>
                        {
                            self.toggle_soundproof_enabled();
                        }
                        KeyCode::Enter
                            if self.is_settings()
                                && self.settings_row == SETTINGS_SOUNDPROOF_SKIP_ROW =>
                        {
                            self.toggle_soundproof_auto_skip();
                        }
                        KeyCode::Enter
                            if self.is_settings()
                                && self.settings_row == SETTINGS_SPONSORBLOCK_ROW =>
                        {
                            self.settings_page = SettingsPage::SponsorBlock;
                        }
                        KeyCode::Char('c')
                            if self.is_settings() && self.settings_row == SETTINGS_ACCOUNT_ROW =>
                        {
                            self.open_cookie_input(CookieInputKind::Header);
                        }
                        KeyCode::Char('d')
                            if self.is_settings() && self.settings_row == SETTINGS_ACCOUNT_ROW =>
                        {
                            self.remove_cookie();
                        }
                        _ => {}
                    }
                } else {
                    match key.code {
                        KeyCode::Char('q') | KeyCode::Esc => self.quit_confirmation = true,
                        KeyCode::Up | KeyCode::Char('k') => self.previous_nav(),
                        KeyCode::Down | KeyCode::Char('j') => self.next_nav(),
                        KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter => {
                            self.focus = Focus::Content;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn submit_search(&mut self) {
        let query = self.search_query.trim().to_owned();
        if query.is_empty() {
            return;
        }
        let Some(ytmusic) = self.ytmusic.clone() else {
            let message = "YouTube Music is still initializing. Try again shortly.";
            self.search_error = Some(message.to_owned());
            self.notification = Some(Notification::warning("Not ready", message));
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.runtime.spawn(async move {
            let _ = sender.send(ytmusic.search(&query).await);
        });
        self.search_editing = false;
        self.search_complete = false;
        self.search_error = None;
        self.search_receiver = Some(receiver);
    }

    fn poll_search(&mut self) {
        let Some(receiver) = &self.search_receiver else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(results)) => {
                self.search_items = search_items(results);
                self.search_state
                    .select((!self.search_items.is_empty()).then_some(0));
                self.search_complete = true;
                self.search_error = None;
                self.search_receiver = None;
            }
            Ok(Err(error)) => {
                self.search_items.clear();
                self.search_state.select(None);
                self.search_complete = true;
                self.search_error = Some(format!("Search failed: {error}"));
                self.search_receiver = None;
            }
            Err(TryRecvError::Disconnected) => {
                self.search_items.clear();
                self.search_state.select(None);
                self.search_complete = true;
                self.search_error = Some("The search task stopped unexpectedly.".to_owned());
                self.search_receiver = None;
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn poll_initialization(&mut self) {
        let Some(receiver) = &self.init_receiver else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok((ytmusic, identity))) => {
                self.init_receiver = None;
                self.init_with_cookie = false;
                self.has_credentials = identity.is_some() || self.has_credentials;
                self.account_identity = identity;
                self.activate_client(ytmusic);
                self.notification = Some(Notification::success(
                    "Connected",
                    if self.account_identity.is_some() {
                        "Signed in to YouTube Music."
                    } else {
                        "YouTube Music initialized successfully."
                    },
                ));
            }
            Ok(Err(error)) => {
                self.init_receiver = None;
                if self.init_with_cookie {
                    self.start_initialization(None);
                    self.notification = Some(Notification::warning(
                        "Cookie not accepted",
                        format!("{error}. Starting an anonymous session."),
                    ));
                } else {
                    self.home_error = Some(format!("Initialization failed: {error}"));
                    self.notification = Some(Notification::error(
                        "Initialization failed",
                        error.to_string(),
                    ));
                }
            }
            Err(TryRecvError::Disconnected) => {
                self.init_receiver = None;
                if self.init_with_cookie {
                    self.start_initialization(None);
                    self.notification = Some(Notification::warning(
                        "Cookie validation stopped",
                        "Starting an anonymous session.",
                    ));
                } else {
                    self.home_error = Some("The background task stopped unexpectedly.".to_owned());
                    self.notification = Some(Notification::error(
                        "Initialization failed",
                        "The background task stopped unexpectedly.",
                    ));
                }
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn poll_authentication(&mut self) {
        let Some(receiver) = &self.auth_receiver else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok((ytmusic, identity, credentials))) => {
                self.auth_receiver = None;
                if let Err(error) = credentials.save() {
                    self.notification = Some(Notification::error("Cookie not saved", error));
                    return;
                }
                self.has_credentials = true;
                self.account_identity = Some(identity);
                self.activate_client(ytmusic);
                self.notification = Some(Notification::success(
                    "Signed in",
                    "Your YouTube Music account is connected.",
                ));
            }
            Ok(Err(error)) => {
                self.auth_receiver = None;
                self.notification = Some(Notification::error(
                    "Cookie not accepted",
                    error.to_string(),
                ));
            }
            Err(TryRecvError::Disconnected) => {
                self.auth_receiver = None;
                self.notification = Some(Notification::error(
                    "Sign-in failed",
                    "The validation task stopped unexpectedly.",
                ));
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn activate_client(&mut self, ytmusic: YTMusic) {
        let home_client = ytmusic.clone();
        let (sender, receiver) = mpsc::channel();
        self.runtime.spawn(async move {
            let _ = sender.send(home_client.get_home().await);
        });
        self.ytmusic = Some(ytmusic);
        self.home_shelves.clear();
        self.home_shelf = 0;
        self.home_state.select(None);
        self.home_error = None;
        self.home_receiver = Some(receiver);
        self.search_receiver = None;
        self.play_receiver = None;
        self.up_next_receiver = None;
        self.playlist_receiver = None;
    }

    fn start_initialization(&mut self, cookie: Option<String>) {
        let has_cookie = cookie.is_some();
        let (sender, receiver) = mpsc::channel();
        self.runtime.spawn(async move {
            let _ = sender.send(initialize_client(cookie).await);
        });
        self.ytmusic = None;
        self.init_receiver = Some(receiver);
        self.init_with_cookie = has_cookie;
        self.home_receiver = None;
        self.home_shelves.clear();
        self.home_state.select(None);
        self.home_error = None;
        self.search_receiver = None;
        self.play_receiver = None;
        self.up_next_receiver = None;
        self.playlist_receiver = None;
    }

    fn poll_home(&mut self) {
        let Some(receiver) = &self.home_receiver else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(feed)) => {
                self.home_shelves = home_shelves(feed);
                self.home_shelf = 0;
                self.home_state.select(
                    self.home_shelves
                        .first()
                        .is_some_and(|shelf| !shelf.items.is_empty())
                        .then_some(0),
                );
                self.home_receiver = None;
            }
            Ok(Err(error)) => {
                let message = format!("Failed to load home feed: {error}");
                self.home_error = Some(message.clone());
                self.home_receiver = None;
                self.notification = Some(Notification::error("Home feed failed", message));
            }
            Err(TryRecvError::Disconnected) => {
                let message = "The home feed task stopped unexpectedly.".to_owned();
                self.home_error = Some(message.clone());
                self.home_receiver = None;
                self.notification = Some(Notification::error("Home feed failed", message));
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn poll_play_request(&mut self) {
        let Some(receiver) = &self.play_receiver else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(stream)) => {
                self.play_receiver = None;
                self.player = None;
                self.playback.stream_url = Some(stream.url.clone());
                self.playback.watch_tracking = stream.tracking.clone();
                if let Some(track) = &mut self.playback.track {
                    track.views = stream.views;
                    track.likes = stream.likes;
                }
                match MpvPlayer::start(&stream.url) {
                    Ok(mut player) => {
                        if self.pause_on_load
                            && let Err(error) = player.set_paused(true)
                        {
                            self.pause_on_load = false;
                            self.playback_error(format!("Could not pause: {error}"));
                            return;
                        }
                        self.player = Some(player);
                        self.playback.position = 0.0;
                        self.playback.duration = 0.0;
                        self.pending_pause = self.pause_on_load.then_some(true);
                        self.playback.status = if self.pause_on_load {
                            PlaybackStatus::Paused
                        } else {
                            PlaybackStatus::Loading
                        };
                        self.pause_on_load = false;
                    }
                    Err(error) => self.playback_error(format!("Could not start mpv: {error}")),
                }
            }
            Ok(Err(error)) => {
                self.play_receiver = None;
                self.playback_error(format!("Could not resolve audio stream: {error}"));
            }
            Err(TryRecvError::Disconnected) => {
                self.play_receiver = None;
                self.playback_error("The playback task stopped unexpectedly.".to_owned());
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn poll_lyrics(&mut self) {
        let Some(receiver) = &self.lyrics_receiver else {
            return;
        };
        match receiver.try_recv() {
            Ok((video_id, result)) => {
                self.lyrics_receiver = None;
                let current_video_id = self
                    .playback
                    .track
                    .as_ref()
                    .map(|track| track.video_id.as_str());
                if !lyrics_response_matches(current_video_id, &video_id) {
                    return;
                }
                self.lyrics_loading = false;
                match result {
                    Ok(lyrics) => self.lyrics = lyrics,
                    Err(error) => self.lyrics_error = Some(error.to_string()),
                }
            }
            Err(TryRecvError::Disconnected) => {
                self.lyrics_receiver = None;
                self.lyrics_loading = false;
                self.lyrics_error = Some("The lyrics task stopped unexpectedly.".to_owned());
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn poll_sponsorblock(&mut self) {
        let Some(receiver) = &self.sponsorblock_receiver else {
            return;
        };
        match receiver.try_recv() {
            Ok((video_id, categories, result)) => {
                self.sponsorblock_receiver = None;
                let current_video_id = self
                    .playback
                    .track
                    .as_ref()
                    .map(|track| track.video_id.as_str());
                let enabled = self.config.sponsorblock.enabled_categories();
                if !sponsorblock_response_matches(
                    current_video_id,
                    &enabled,
                    &video_id,
                    &categories,
                ) {
                    return;
                }
                match result {
                    Ok(segments) => {
                        self.sponsorblock_video_id = Some(video_id);
                        self.sponsorblock_segments = segments;
                        self.maybe_auto_skip(self.playback.position);
                    }
                    Err(error) => self.append_playback_diagnostic(error),
                }
            }
            Err(TryRecvError::Disconnected) => self.sponsorblock_receiver = None,
            Err(TryRecvError::Empty) => {}
        }
    }

    fn poll_playlist(&mut self) {
        let Some(receiver) = &self.playlist_receiver else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(playlist)) => {
                self.playlist_receiver = None;
                let title = playlist.title;
                let tracks = playlist
                    .tracks
                    .into_iter()
                    .map(playback_track)
                    .collect::<Vec<_>>();
                let Some(first) = tracks.first().cloned() else {
                    self.notification = Some(Notification::warning(
                        "Playlist unavailable",
                        "This playlist has no playable tracks.",
                    ));
                    return;
                };
                let last_video_id = tracks
                    .last()
                    .map(|track| track.video_id.clone())
                    .unwrap_or_else(|| first.video_id.clone());
                self.playback.queue = tracks;
                self.playback.queue_index = Some(0);
                self.up_next_state.select(Some(0));
                self.request_play(first, false, None, false);
                self.request_up_next(last_video_id, None, UpNextLoadMode::Append);
                self.notification =
                    Some(Notification::info("Playlist", format!("Playing {title}")));
                self.maybe_soundproof_skip();
            }
            Ok(Err(error)) => {
                self.playlist_receiver = None;
                self.notification = Some(Notification::error(
                    "Playlist failed",
                    format!("Could not load playlist: {error}"),
                ));
            }
            Err(TryRecvError::Disconnected) => {
                self.playlist_receiver = None;
                self.notification = Some(Notification::error(
                    "Playlist failed",
                    "The playlist task stopped unexpectedly.",
                ));
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn poll_up_next(&mut self) {
        let Some(receiver) = &self.up_next_receiver else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(queue)) => {
                self.up_next_receiver = None;
                self.playback.queue_loading = false;
                self.playback.queue_error = None;
                if matches!(self.up_next_mode, UpNextLoadMode::Append) {
                    append_automix(&mut self.playback.queue, queue);
                    self.maybe_soundproof_skip();
                    return;
                }
                let current_track = self.playback.track.clone();
                let mut tracks = queue
                    .tracks
                    .into_iter()
                    .map(playback_track)
                    .collect::<Vec<_>>();
                let current_index = current_track.as_ref().and_then(|current| {
                    tracks
                        .get(queue.current_index)
                        .filter(|track| track.video_id == current.video_id)
                        .map(|_| queue.current_index)
                        .or_else(|| {
                            tracks
                                .iter()
                                .position(|track| track.video_id == current.video_id)
                        })
                });
                let current_index = match (current_index, current_track) {
                    (Some(index), _) => index,
                    (None, Some(current)) => {
                        tracks.insert(0, current);
                        0
                    }
                    (None, None) => queue.current_index.min(tracks.len().saturating_sub(1)),
                };
                self.playback.queue = tracks;
                self.playback.queue_index =
                    (!self.playback.queue.is_empty()).then_some(current_index);
                if let Some(index) = self.playback.queue_index
                    && let Some(current) = self.playback.track.as_mut()
                    && let Some(enriched) = self.playback.queue.get(index)
                    && current.video_id == enriched.video_id
                {
                    if current.album.is_none() {
                        current.album = enriched.album.clone();
                    }
                    if current.art_url.is_none() {
                        current.art_url = enriched.art_url.clone();
                    }
                    if current.duration.is_none() {
                        current.duration = enriched.duration.clone();
                    }
                }
                self.up_next_state.select(self.playback.queue_index);
                self.up_next_move = false;
                self.maybe_soundproof_skip();
            }
            Ok(Err(error)) => {
                self.up_next_receiver = None;
                self.playback.queue_loading = false;
                self.playback.queue_error = Some(format!("Could not load Automix: {error}"));
            }
            Err(TryRecvError::Disconnected) => {
                self.up_next_receiver = None;
                self.playback.queue_loading = false;
                self.playback.queue_error =
                    Some("The Automix task stopped unexpectedly.".to_owned());
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn poll_player_events(&mut self) {
        loop {
            let event = self
                .player
                .as_ref()
                .and_then(|player| player.try_recv().ok());
            let Some(event) = event else { break };
            match event {
                PlayerEvent::FileLoaded
                    if !matches!(self.playback.status, PlaybackStatus::Paused) =>
                {
                    self.mark_playing();
                }
                PlayerEvent::FileLoaded => {}
                PlayerEvent::Position(position) => {
                    self.playback.position = position;
                    if matches!(self.playback.status, PlaybackStatus::Loading) {
                        self.mark_playing();
                    }
                    if !self.update_pending_auto_skip(position) {
                        self.maybe_auto_skip(position);
                    }
                }
                PlayerEvent::Seeked(position) => {
                    self.playback.position = position;
                    self.mpris.seeked(position);
                    self.update_pending_auto_skip(position);
                }
                PlayerEvent::Duration(duration) => {
                    self.playback.duration = duration;
                    self.maybe_auto_skip(self.playback.position);
                }
                PlayerEvent::Paused(paused) => {
                    if self
                        .pending_pause
                        .is_some_and(|expected| paused != expected)
                    {
                        continue;
                    }
                    self.pending_pause = None;
                    if matches!(
                        self.playback.status,
                        PlaybackStatus::Resolving | PlaybackStatus::Loading
                    ) {
                        continue;
                    }
                    self.playback.status = if paused {
                        PlaybackStatus::Paused
                    } else {
                        PlaybackStatus::Playing
                    };
                }
                PlayerEvent::EndOfFile => self.advance_after_end_of_file(),
                PlayerEvent::Diagnostic(message) => self.append_playback_diagnostic(message),
                PlayerEvent::Error(error) => self.playback_error(format!("mpv error: {error}")),
            }
        }
        while let Some(spectrum) = self
            .player
            .as_ref()
            .and_then(|player| player.try_recv_spectrum().ok())
        {
            self.playback.spectrum = spectrum;
        }
    }

    fn poll_mpris_commands(&mut self) -> bool {
        loop {
            let command = match self.mpris.try_recv() {
                Ok(command) => command,
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return false,
            };
            match command {
                MprisCommand::Next => self.next_track(),
                MprisCommand::Previous => self.previous_track(),
                MprisCommand::Pause => self.pause(),
                MprisCommand::PlayPause => self.play_pause(),
                MprisCommand::Stop => self.stop_playback(),
                MprisCommand::Play => self.play(),
                MprisCommand::Seek(offset) => {
                    if self.player.is_some() && self.playback.duration > 0.0 {
                        let offset = offset as f64 / 1_000_000.0;
                        if self.playback.position + offset > self.playback.duration {
                            self.next_track();
                        } else {
                            self.seek(offset);
                        }
                    }
                }
                MprisCommand::SetPosition { track_id, position } => {
                    let snapshot =
                        MprisSnapshot::from_playback(&self.playback, self.player.is_some());
                    let position = position as f64 / 1_000_000.0;
                    if snapshot.track_id() == Some(track_id.as_str())
                        && self.player.is_some()
                        && self.playback.duration > 0.0
                        && position >= 0.0
                        && position < self.playback.duration
                    {
                        self.seek_absolute(position);
                    }
                }
                MprisCommand::Quit => return true,
            }
        }
    }

    fn publish_mpris(&mut self) {
        let snapshot = MprisSnapshot::from_playback(&self.playback, self.player.is_some());
        if self.last_mpris_snapshot.as_ref() != Some(&snapshot) {
            self.mpris.publish(snapshot.clone());
            self.last_mpris_snapshot = Some(snapshot);
        }
    }

    fn expire_notification(&mut self) {
        if self
            .notification
            .as_ref()
            .is_some_and(|notification| Instant::now() >= notification.expires_at)
        {
            self.notification = None;
        }
    }

    fn is_search_list(&self) -> bool {
        self.nav.selected() == Some(1)
    }
    fn is_home_list(&self) -> bool {
        self.nav.selected() == Some(0)
    }

    fn is_settings(&self) -> bool {
        self.nav.selected() == Some(2)
    }

    fn accent_color(&self) -> Color {
        ACCENT_COLORS[self.settings_state.selected().unwrap_or(DEFAULT_ACCENT)].color()
    }

    fn previous_accent(&mut self) {
        let selected = self.settings_state.selected().unwrap_or(DEFAULT_ACCENT);
        self.select_accent(selected.saturating_sub(1));
    }

    fn next_accent(&mut self) {
        let selected = self.settings_state.selected().unwrap_or(DEFAULT_ACCENT);
        self.select_accent((selected + 1).min(ACCENT_COLORS.len() - 1));
    }

    fn select_accent(&mut self, index: usize) {
        self.settings_state.select(Some(index));
        self.config.accent = ACCENT_COLORS[index].name.to_owned();
        if let Err(error) = self.config.save() {
            self.notification = Some(Notification::warning("Config not saved", error));
        }
    }

    fn toggle_watch_history(&mut self) {
        self.config.watch_history = !self.config.watch_history;
        if let Err(error) = self.config.save() {
            self.notification = Some(Notification::warning("Config not saved", error));
        }
        let message = if self.config.watch_history {
            if self.account_identity.is_some() {
                "Plays will now sync to your YouTube Music watch history."
            } else {
                "Plays will sync once you sign in to YouTube Music."
            }
        } else {
            "Playback is no longer reported to your watch history."
        };
        self.notification = Some(Notification::info("Watch history", message));
    }

    fn toggle_mini_player_layout(&mut self) {
        self.config.mini_player_layout = match self.config.mini_player_layout {
            MiniPlayerLayout::Standard => MiniPlayerLayout::Compact,
            MiniPlayerLayout::Compact => MiniPlayerLayout::Standard,
        };
        if let Err(error) = self.config.save() {
            self.notification = Some(Notification::warning("Config not saved", error));
            return;
        }
        let layout = match self.config.mini_player_layout {
            MiniPlayerLayout::Standard => "Standard",
            MiniPlayerLayout::Compact => "Compact",
        };
        self.notification = Some(Notification::info(
            "Mini player",
            format!("Using the {layout} layout."),
        ));
    }

    fn toggle_soundproof_enabled(&mut self) {
        self.config.soundproof.enabled = !self.config.soundproof.enabled;
        if !self.config.soundproof.enabled {
            self.config.soundproof.auto_skip = false;
        }
        if let Err(error) = self.config.save() {
            self.notification = Some(Notification::warning("Config not saved", error));
        }
        self.soundproof_assessed_track = None;
        self.update_soundproof_assessment();
        let message = if self.config.soundproof.enabled {
            "SoundProof enabled (dump-based, no playback data sent)."
        } else {
            "SoundProof disabled."
        };
        self.notification = Some(Notification::info("SoundProof", message));
    }

    fn toggle_soundproof_auto_skip(&mut self) {
        if !self.config.soundproof.enabled {
            self.config.soundproof.enabled = true;
        }
        self.config.soundproof.auto_skip = !self.config.soundproof.auto_skip;
        if let Err(error) = self.config.save() {
            self.notification = Some(Notification::warning("Config not saved", error));
        }
        self.soundproof_assessed_track = None;
        self.update_soundproof_assessment();
        let message = if self.config.soundproof.auto_skip {
            "Auto-skip AI artists enabled."
        } else {
            "Auto-skip AI artists disabled."
        };
        self.notification = Some(Notification::info("SoundProof", message));
    }

    fn soundproof_policy(&self) -> AiDetectionPolicy {
        AiDetectionPolicy {
            minimum_ai_percent: self.config.soundproof.min_ai_percent,
            minimum_votes: self.config.soundproof.min_votes as u64,
        }
    }

    fn poll_soundproof(&mut self) {
        if !self.config.soundproof.enabled {
            return;
        }
        let had_directory = self.soundproof_state.directory.is_some();
        self.soundproof_loader
            .request(&self.runtime, &mut self.soundproof_state);
        self.soundproof_loader.poll(&mut self.soundproof_state);
        self.soundproof_live.poll(&self.runtime);
        self.apply_soundproof_overrides();
        if let Some(error) = self.soundproof_live.take_error() {
            self.notification = Some(Notification::warning("SoundProof", error));
        }
        let directory_now = self.soundproof_state.directory.is_some();
        let directory_became_available = !had_directory && directory_now;
        self.refresh_soundproof_assessment(directory_became_available, directory_became_available);
        if self.screen == Screen::Player {
            self.load_soundproof_live_status();
        }
    }

    /// Layers the non-expired SoundProof server votes over the daily dump.
    fn apply_soundproof_overrides(&mut self) {
        let overrides = self.soundproof_live.active_overrides();
        let Some(directory) = self.soundproof_state.directory.as_mut() else {
            return;
        };
        directory.sync_overrides(overrides);
    }

    /// Reads live votes for the current artist while the player is open.
    fn load_soundproof_live_status(&mut self) {
        let Some(target) = self.soundproof_vote_target() else {
            return;
        };
        self.soundproof_live.load_status(&self.runtime, target);
    }

    fn reload_soundproof_live_status(&mut self) {
        if !self.config.soundproof.enabled {
            return;
        }
        let Some(target) = self.soundproof_vote_target() else {
            return;
        };
        self.soundproof_live.reload_status(&self.runtime, target);
        self.notification = Some(Notification::info(
            "SoundProof",
            "Refreshing artist votes...",
        ));
    }

    fn soundproof_vote_target(&self) -> Option<VoteTarget> {
        VoteTarget::from_assessment(
            &self.soundproof_assessment,
            self.playback
                .track
                .as_ref()
                .map(|track| track.artist.as_str()),
        )
    }

    fn vote_soundproof(&mut self, side: VoteSide) {
        if !self.config.soundproof.enabled {
            return;
        }
        if self.soundproof_live.state() != LiveState::Ready {
            self.notification = Some(Notification::warning(
                "SoundProof",
                "Votes are still loading for this track.",
            ));
            return;
        }
        if self.soundproof_votes_locked() {
            self.notification = Some(Notification::warning(
                "SoundProof",
                "This artist is verified; voting is closed.",
            ));
            return;
        }
        if !self.soundproof_live.vote(&self.runtime, side) {
            return;
        }
        self.notification = Some(Notification::info(
            "SoundProof",
            format!(
                "Vote sent: {}. Voting the same side again removes it.",
                side.label()
            ),
        ));
    }

    fn soundproof_votes_locked(&self) -> bool {
        self.soundproof_live
            .status()
            .is_some_and(|status| status.verified)
            || self
                .soundproof_assessment
                .artist
                .as_ref()
                .is_some_and(|artist| artist.verified)
    }

    fn update_soundproof_assessment(&mut self) {
        self.refresh_soundproof_assessment(true, false);
    }

    fn refresh_soundproof_assessment(
        &mut self,
        allow_auto_skip: bool,
        directory_became_available: bool,
    ) {
        if !self.config.soundproof.enabled {
            self.soundproof_assessment = ArtistAssessment::unavailable();
            self.soundproof_assessed_track =
                self.playback.track.as_ref().map(|t| t.video_id.clone());
            return;
        }

        let Some(track) = self.playback.track.as_ref() else {
            self.soundproof_assessment = ArtistAssessment::unknown();
            self.soundproof_assessed_track = None;
            return;
        };

        let track_id = track.video_id.clone();
        let same_track = self.soundproof_assessed_track.as_deref() == Some(track_id.as_str());
        let needs_directory_refresh = same_track
            && directory_became_available
            && self.soundproof_assessment.status == ArtistStatus::Unavailable;

        if same_track && !needs_directory_refresh {
            // Keep verdict in sync with loading/unavailable state transitions for same track
            // when data isn't newly available (e.g. still loading) by recomputing cheaply.
            let recomputed = self.soundproof_policy().assess_credit(
                self.soundproof_state.directory.as_ref(),
                Some(&track.artist),
            );
            if recomputed != self.soundproof_assessment {
                self.soundproof_assessment = recomputed;
            }
            return;
        }

        self.soundproof_assessed_track = Some(track_id);
        self.soundproof_assessment = self.soundproof_policy().assess_credit(
            self.soundproof_state.directory.as_ref(),
            Some(&track.artist),
        );

        if allow_auto_skip {
            self.maybe_soundproof_skip();
        }
    }

    fn maybe_soundproof_skip(&mut self) {
        if !self.config.soundproof.enabled || !self.config.soundproof.auto_skip {
            return;
        }
        if self.soundproof_assessment.status != ArtistStatus::Ai {
            return;
        }
        let Some(current_index) = self.playback.queue_index else {
            return;
        };
        if current_index + 1 >= self.playback.queue.len() {
            return;
        }
        let Some(target_index) = self.soundproof_skip_target(current_index) else {
            self.notification = Some(Notification::warning(
                "SoundProof",
                "No non-AI tracks left in the queue.",
            ));
            return;
        };
        let skipped = target_index.saturating_sub(current_index + 1);
        if self.config.soundproof.show_toast_on_skip {
            let artist = self
                .soundproof_assessment
                .artist
                .as_ref()
                .map_or("AI artist", |artist| artist.name.as_str());
            let message = if skipped == 0 {
                format!("Skipping {artist} — flagged AI.")
            } else {
                format!("Skipping {artist} and {skipped} more AI track(s).")
            };
            self.notification = Some(Notification::info("Skipped (SoundProof)", message));
        }
        self.move_queue_index(target_index);
    }

    /// Index of the first queued track after `current_index` that is not AI-flagged.
    fn soundproof_skip_target(&self, current_index: usize) -> Option<usize> {
        let directory = self.soundproof_state.directory.as_ref()?;
        let policy = self.soundproof_policy();
        (current_index + 1..self.playback.queue.len()).find(|&index| {
            let track = &self.playback.queue[index];
            policy
                .assess_credit(Some(directory), Some(&track.artist))
                .status
                != ArtistStatus::Ai
        })
    }

    fn toggle_sponsorblock_category(&mut self) {
        let index = self.sponsorblock_state.selected().unwrap_or_default();
        let category = SponsorBlockCategory::ALL[index];
        self.config.sponsorblock.toggle(category);
        if let Err(error) = self.config.save() {
            self.notification = Some(Notification::warning("Config not saved", error));
        }
        self.refresh_sponsorblock_segments();
    }

    fn open_cookie_input(&mut self, kind: CookieInputKind) {
        if self.auth_receiver.is_some() {
            self.notification = Some(Notification::info(
                "Validating cookie",
                "Wait for the current sign-in attempt to finish.",
            ));
            return;
        }
        self.cookie_input_kind = kind;
        self.cookie_input = Some(String::new());
    }

    fn append_cookie_input(&mut self, text: &str) {
        let Some(input) = &mut self.cookie_input else {
            return;
        };
        let remaining = (16_usize * 1024).saturating_sub(input.len());
        input.extend(text.chars().take(remaining));
    }

    fn submit_cookie(&mut self) {
        let Some(input) = self.cookie_input.take() else {
            return;
        };
        let credentials = match self.cookie_input_kind {
            CookieInputKind::NetscapeFile => Credentials::from_netscape_file(&input),
            CookieInputKind::Header => Credentials::new(&input),
        };
        let credentials = match credentials {
            Ok(credentials) => credentials,
            Err(error) => {
                self.notification = Some(Notification::warning("Invalid credentials", error));
                return;
            }
        };
        let cookie = credentials.cookie().to_owned();
        let (sender, receiver) = mpsc::channel();
        self.runtime.spawn(async move {
            let result = async {
                let ytmusic = YTMusic::new(Some(cookie)).await?;
                let identity = ytmusic.account_identity().await?;
                Ok((ytmusic, identity, credentials))
            }
            .await;
            let _ = sender.send(result);
        });
        self.auth_receiver = Some(receiver);
        self.notification = Some(Notification::info(
            "Validating cookie",
            "Checking your YouTube Music account...",
        ));
    }

    fn remove_cookie(&mut self) {
        if !self.has_credentials && self.account_identity.is_none() {
            self.notification = Some(Notification::info(
                "Not signed in",
                "There is no saved cookie to remove.",
            ));
            return;
        }
        if let Err(error) = Credentials::remove() {
            self.notification = Some(Notification::error("Cookie not removed", error));
            return;
        }
        self.auth_receiver = None;
        self.cookie_input = None;
        self.has_credentials = false;
        self.account_identity = None;
        self.start_initialization(None);
        self.notification = Some(Notification::success(
            "Signed out",
            "The local browser cookie was removed.",
        ));
    }

    fn previous_home(&mut self) {
        let selected = self.home_state.selected().unwrap_or_default();
        self.home_state.select(Some(selected.saturating_sub(1)));
    }

    fn next_home(&mut self) {
        let track_count = self
            .home_shelves
            .get(self.home_shelf)
            .map_or(0, |s| s.items.len());
        if track_count == 0 {
            return;
        }
        let selected = self.home_state.selected().unwrap_or_default();
        self.home_state
            .select(Some((selected + 1).min(track_count - 1)));
    }

    fn previous_home_shelf(&mut self) {
        self.home_shelf = self.home_shelf.saturating_sub(1);
        self.reset_home_selection();
    }

    fn next_home_shelf(&mut self) {
        if self.home_shelves.is_empty() {
            return;
        }
        self.home_shelf = (self.home_shelf + 1).min(self.home_shelves.len() - 1);
        self.reset_home_selection();
    }

    fn reset_home_selection(&mut self) {
        let has_tracks = self
            .home_shelves
            .get(self.home_shelf)
            .is_some_and(|s| !s.items.is_empty());
        self.home_state.select(has_tracks.then_some(0));
    }

    fn previous_search(&mut self) {
        let selected = self.search_state.selected().unwrap_or_default();
        self.search_state.select(Some(selected.saturating_sub(1)));
    }

    fn next_search(&mut self) {
        if self.search_items.is_empty() {
            return;
        }
        let selected = self.search_state.selected().unwrap_or_default();
        self.search_state
            .select(Some((selected + 1).min(self.search_items.len() - 1)));
    }

    fn select_home_item(&mut self) {
        let Some(index) = self.home_state.selected() else {
            return;
        };
        let entry = &self.home_shelves[self.home_shelf].items[index];
        if let Some(track) = entry.playback_track() {
            let playlist_id = entry.playlist_id().map(ToOwned::to_owned);
            self.request_play(track, true, playlist_id, false);
        } else if let HomeEntry::Playlist {
            browse_id, title, ..
        } = entry
        {
            self.request_playlist(browse_id.clone(), title.clone());
        } else {
            self.notification = Some(Notification::info("Browse", entry.browse_message()));
        }
    }

    fn select_search_item(&mut self) {
        if self.search_items.is_empty() {
            self.search_editing = true;
            return;
        }
        let Some(index) = self.search_state.selected() else {
            return;
        };
        if let Some(video_id) = &self.search_items[index].video_id {
            let track = PlaybackTrack {
                video_id: video_id.clone(),
                title: self.search_items[index].title.clone(),
                artist: self.search_items[index].detail.clone(),
                album: self.search_items[index].album.clone(),
                art_url: self.search_items[index].art_url.clone(),
                duration: None,
                views: None,
                likes: None,
            };
            self.request_play(track, true, None, false);
        } else if self.search_items[index].kind == "Playlist"
            && let Some(browse_id) = self.search_items[index].browse_id.clone()
        {
            let title = self.search_items[index].title.clone();
            self.request_playlist(browse_id, title);
        } else {
            self.notification = Some(Notification::warning(
                "Not playable",
                "Select a song or video result.",
            ));
        }
    }

    fn request_playlist(&mut self, playlist_id: String, title: String) {
        let Some(ytmusic) = self.ytmusic.clone() else {
            self.notification = Some(Notification::warning(
                "Not ready",
                "YouTube Music is still initializing.",
            ));
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.runtime.spawn(async move {
            let _ = sender.send(ytmusic.get_playlist(&playlist_id).await);
        });
        self.up_next_receiver = None;
        self.playlist_receiver = Some(receiver);
        self.notification = Some(Notification::info("Playlist", format!("Loading {title}")));
    }

    fn request_play(
        &mut self,
        track: PlaybackTrack,
        load_queue: bool,
        playlist_id: Option<String>,
        start_paused: bool,
    ) {
        let Some(ytmusic) = self.ytmusic.clone() else {
            self.notification = Some(Notification::warning(
                "Not ready",
                "YouTube Music is still initializing.",
            ));
            return;
        };
        self.playlist_receiver = None;
        self.up_next_move = false;
        self.send_final_watch_report();
        self.player = None;
        self.pause_on_load = start_paused;
        self.pending_pause = None;
        self.playback.watch_tracking = None;
        self.last_watch_report = None;
        self.soundproof_assessed_track = None;
        let video_id = track.video_id.clone();
        self.request_lyrics(&track);
        self.request_sponsorblock_segments(video_id.clone());
        let sync_history = self.config.watch_history && self.account_identity.is_some();
        let (sender, receiver) = mpsc::channel();
        let stream_video_id = video_id.clone();
        self.runtime.spawn(async move {
            let result = ytmusic
                .get_audio_stream(&stream_video_id, sync_history)
                .await;
            let _ = sender.send(result);
        });
        if load_queue {
            self.request_up_next(video_id, playlist_id, UpNextLoadMode::Replace);
            self.playback.queue = vec![track.clone()];
            self.playback.queue_index = Some(0);
            self.up_next_state.select(Some(0));
        }
        self.play_receiver = Some(receiver);
        self.playback.track = Some(track);
        self.playback.position = 0.0;
        self.playback.duration = 0.0;
        self.playback.status = if start_paused {
            PlaybackStatus::Paused
        } else {
            PlaybackStatus::Resolving
        };
        self.playback.error = None;
        self.playback.diagnostics.clear();
        self.playback.stream_url = None;
        self.playback.stream_copied = false;
        self.update_soundproof_assessment();
    }

    fn request_up_next(
        &mut self,
        video_id: String,
        playlist_id: Option<String>,
        mode: UpNextLoadMode,
    ) {
        let Some(queue_client) = self.ytmusic.clone() else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.runtime.spawn(async move {
            let _ = sender.send(
                queue_client
                    .get_up_next(&video_id, playlist_id.as_deref())
                    .await,
            );
        });
        self.up_next_receiver = Some(receiver);
        self.up_next_mode = mode;
        self.playback.queue_loading = true;
        self.playback.queue_error = None;
    }

    fn request_lyrics(&mut self, track: &PlaybackTrack) {
        self.lyrics_receiver = None;
        self.lyrics = None;
        self.lyrics_error = None;
        self.lyrics_scroll = 0;
        let Some(client) = self.lyrics_client.clone() else {
            self.lyrics_loading = false;
            self.lyrics_error = Some("Could not initialize the lyrics client.".to_owned());
            return;
        };

        let video_id = track.video_id.clone();
        let lyrics_track = LyricsTrack {
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            duration_seconds: track.duration.as_deref().and_then(parse_track_duration),
            video_id: Some(video_id.clone()),
        };
        let (sender, receiver) = mpsc::channel();
        self.runtime.spawn(async move {
            let result = client.fetch(lyrics_track).await;
            let _ = sender.send((video_id, result));
        });
        self.lyrics_receiver = Some(receiver);
        self.lyrics_loading = true;
    }

    fn refresh_lyrics(&mut self) {
        if self.lyrics_loading {
            return;
        }
        let Some(track) = self.playback.track.clone() else {
            self.notification = Some(Notification::info("Lyrics", "Nothing is playing."));
            return;
        };
        self.request_lyrics(&track);
    }

    fn toggle_pause(&mut self) {
        self.play_pause();
    }

    fn pause(&mut self) {
        if matches!(self.playback.status, PlaybackStatus::Paused) {
            return;
        }
        let Some(player) = self.player.as_mut() else {
            return;
        };
        if let Err(error) = player.set_paused(true) {
            self.playback_error(format!("Could not pause: {error}"));
        } else {
            self.pending_pause = Some(true);
            self.playback.status = PlaybackStatus::Paused;
        }
    }

    fn play(&mut self) {
        if matches!(self.playback.status, PlaybackStatus::Paused) {
            let Some(player) = self.player.as_mut() else {
                return;
            };
            if let Err(error) = player.set_paused(false) {
                self.playback_error(format!("Could not resume: {error}"));
            } else {
                self.pending_pause = Some(false);
                self.playback.status = PlaybackStatus::Playing;
            }
        } else if matches!(
            self.playback.status,
            PlaybackStatus::Stopped | PlaybackStatus::Error
        ) && let Some(track) = self.playback.track.clone()
        {
            self.request_play(track, false, None, false);
        }
    }

    fn play_pause(&mut self) {
        if matches!(self.playback.status, PlaybackStatus::Paused) {
            self.play();
        } else if self.player.is_some() {
            self.pause();
        } else {
            self.play();
        }
    }

    fn stop_playback(&mut self) {
        self.send_final_watch_report();
        self.playback.watch_tracking = None;
        self.play_receiver = None;
        self.pause_on_load = false;
        self.pending_pause = None;
        self.player = None;
        self.clear_sponsorblock_state();
        self.playback.status = PlaybackStatus::Stopped;
        self.playback.position = 0.0;
    }

    fn seek(&mut self, seconds: f64) {
        self.pending_auto_skip = None;
        let Some(player) = self.player.as_mut() else {
            return;
        };
        if let Err(error) = player.seek(seconds) {
            self.playback_error(format!("Could not seek: {error}"));
        }
    }

    fn seek_absolute(&mut self, seconds: f64) {
        self.pending_auto_skip = None;
        let Some(player) = self.player.as_mut() else {
            return;
        };
        if let Err(error) = player.seek_absolute(seconds) {
            self.playback_error(format!("Could not seek: {error}"));
        }
    }

    fn refresh_sponsorblock_segments(&mut self) {
        let video_id = self
            .playback
            .track
            .as_ref()
            .filter(|_| {
                !matches!(
                    self.playback.status,
                    PlaybackStatus::Idle | PlaybackStatus::Stopped | PlaybackStatus::Error
                )
            })
            .map(|track| track.video_id.clone());
        if let Some(video_id) = video_id {
            self.request_sponsorblock_segments(video_id);
        } else {
            self.clear_sponsorblock_state();
        }
    }

    fn request_sponsorblock_segments(&mut self, video_id: String) {
        self.clear_sponsorblock_state();
        let categories = self
            .config
            .sponsorblock
            .enabled_categories()
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if categories.is_empty() {
            return;
        }
        let Some(client) = self.sponsorblock.clone() else {
            self.append_playback_diagnostic("SponsorBlock client is unavailable.".to_owned());
            return;
        };
        let request_video_id = video_id.clone();
        let request_categories = categories.clone();
        let (sender, receiver) = mpsc::channel();
        self.runtime.spawn(async move {
            let result = client
                .fetch_segments(&request_video_id, &request_categories)
                .await;
            let _ = sender.send((request_video_id, request_categories, result));
        });
        self.sponsorblock_receiver = Some(receiver);
    }

    fn clear_sponsorblock_state(&mut self) {
        self.sponsorblock_receiver = None;
        self.sponsorblock_video_id = None;
        self.sponsorblock_segments.clear();
        self.pending_auto_skip = None;
        self.recent_auto_skip = None;
    }

    fn maybe_auto_skip(&mut self, position: f64) {
        if self
            .pending_auto_skip
            .as_ref()
            .is_some_and(|attempt| attempt.started_at.elapsed() < AUTO_SKIP_TIMEOUT)
            || self.sponsorblock_video_id.as_deref()
                != self
                    .playback
                    .track
                    .as_ref()
                    .map(|track| track.video_id.as_str())
        {
            return;
        }
        self.pending_auto_skip = None;
        let enabled = self.config.sponsorblock.enabled_categories();
        let Some(mut target) = skip_target(position, &self.sponsorblock_segments, &enabled) else {
            return;
        };
        if self.playback.duration <= 0.0 || target > self.playback.duration + 0.5 {
            return;
        }
        target = target.min(self.playback.duration);
        if self.recent_auto_skip.as_ref().is_some_and(|attempt| {
            attempt.target == target && attempt.started_at.elapsed() < AUTO_SKIP_REPEAT_GUARD
        }) {
            return;
        }
        let Some(player) = self.player.as_mut() else {
            return;
        };
        let started_at = Instant::now();
        self.pending_auto_skip = Some(AutoSkipAttempt { target, started_at });
        self.recent_auto_skip = Some(AutoSkipAttempt { target, started_at });
        if let Err(error) = player.seek_absolute(target) {
            self.pending_auto_skip = None;
            self.append_playback_diagnostic(format!("SponsorBlock skip failed: {error}"));
        }
    }

    fn update_pending_auto_skip(&mut self, position: f64) -> bool {
        let Some(attempt) = &self.pending_auto_skip else {
            return false;
        };
        if position >= attempt.target || attempt.started_at.elapsed() >= AUTO_SKIP_TIMEOUT {
            self.pending_auto_skip = None;
        }
        true
    }

    fn expire_auto_skip_attempt(&mut self) {
        if self
            .pending_auto_skip
            .as_ref()
            .is_some_and(|attempt| attempt.started_at.elapsed() >= AUTO_SKIP_TIMEOUT)
        {
            self.pending_auto_skip = None;
        }
    }

    fn next_track(&mut self) {
        let Some(current) = self.playback.queue_index else {
            return;
        };
        let next = current + 1;
        if next < self.playback.queue.len() {
            self.move_queue_index(next);
        }
    }

    fn advance_after_end_of_file(&mut self) {
        let has_next = self
            .playback
            .queue_index
            .is_some_and(|index| index + 1 < self.playback.queue.len());
        if has_next {
            self.next_track();
        } else {
            self.send_final_watch_report();
            self.player = None;
            self.playback.status = PlaybackStatus::Stopped;
            self.notification = Some(Notification::info("Queue finished", "No next track."));
        }
    }

    fn previous_track(&mut self) {
        let Some(current) = self.playback.queue_index else {
            return;
        };
        if current > 0 {
            self.move_queue_index(current - 1);
        }
    }

    fn move_queue_index(&mut self, index: usize) {
        let Some(track) = self.playback.queue.get(index).cloned() else {
            return;
        };
        self.playback.queue_index = Some(index);
        self.up_next_state.select(Some(index));
        if queue_navigation_stays_stopped(&self.playback.status) {
            self.play_receiver = None;
            self.player = None;
            self.request_lyrics(&track);
            self.soundproof_assessed_track = None;
            self.playback.track = Some(track);
            self.playback.position = 0.0;
            self.playback.duration = 0.0;
            self.playback.error = None;
            self.playback.stream_url = None;
            self.update_soundproof_assessment();
        } else {
            let start_paused = matches!(self.playback.status, PlaybackStatus::Paused);
            self.request_play(track, false, None, start_paused);
        }
    }

    fn play_queue_index(&mut self, index: usize) {
        let Some(track) = self.playback.queue.get(index).cloned() else {
            return;
        };
        self.playback.queue_index = Some(index);
        self.up_next_state.select(Some(index));
        self.request_play(track, false, None, false);
    }

    fn previous_up_next(&mut self) {
        let selected = self.up_next_state.selected().unwrap_or_default();
        self.up_next_state.select(Some(selected.saturating_sub(1)));
    }

    fn next_up_next(&mut self) {
        if self.playback.queue.is_empty() {
            return;
        }
        let selected = self.up_next_state.selected().unwrap_or_default();
        self.up_next_state
            .select(Some((selected + 1).min(self.playback.queue.len() - 1)));
    }

    fn play_selected_up_next(&mut self) {
        if let Some(index) = self.up_next_state.selected() {
            self.play_queue_index(index);
        }
    }

    fn copy_current_track_url(&mut self) {
        let Some(track) = self.playback.track.as_ref() else {
            self.notification = Some(Notification::warning(
                "Nothing playing",
                "Start a song before copying its link.",
            ));
            return;
        };
        let url = watch_url(&track.video_id);
        self.notification = Some(match copy_to_clipboard(&url) {
            Ok(()) => Notification::success("Link copied", url),
            Err(error) => Notification::error("Could not copy link", error.to_string()),
        });
    }

    fn upcoming_selection(&self) -> Option<usize> {
        let index = self.up_next_state.selected()?;
        self.playback.is_upcoming(index).then_some(index)
    }

    fn notify_queue_busy(&mut self) {
        self.notification = Some(Notification::warning(
            "Queue rebuilding",
            "Wait for the queue to finish loading.",
        ));
    }

    fn play_next_upcoming(&mut self) {
        if self.playback.queue_loading {
            self.notify_queue_busy();
            return;
        }
        let Some(current) = self.playback.queue_index else {
            self.notify_no_upcoming_song();
            return;
        };
        let Some(index) = self.upcoming_selection() else {
            self.notify_no_upcoming_song();
            return;
        };
        if index == current + 1 {
            self.notification = Some(Notification::info("Queue", "That song is already up next."));
            return;
        }
        let Some(track) = self.playback.play_next(index) else {
            return;
        };
        self.up_next_state.select(Some(current + 1));
        self.notification = Some(Notification::info(
            "Queue",
            format!("{} plays next", track.title),
        ));
    }

    fn notify_no_upcoming_song(&mut self) {
        self.notification = Some(Notification::warning(
            "No upcoming song",
            "Select a song below the playing one in Up Next.",
        ));
    }

    fn toggle_up_next_move_mode(&mut self) {
        if self.up_next_move {
            self.leave_up_next_move_mode();
            return;
        }
        if self.playback.queue_loading {
            self.notify_queue_busy();
            return;
        }
        if self.upcoming_selection().is_none() {
            self.notify_no_upcoming_song();
            return;
        }
        self.up_next_move = true;
        self.notification = Some(Notification::info(
            "Move mode",
            "Use j/k or the arrow keys to reorder, then v, Enter, or Esc to keep it.",
        ));
    }

    fn leave_up_next_move_mode(&mut self) {
        self.up_next_move = false;
        self.notification = Some(Notification::info("Queue", "Your new order was kept."));
    }

    fn handle_up_next_move_key(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.shift_selected_upcoming(QueueShift::Down);
                true
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.shift_selected_upcoming(QueueShift::Up);
                true
            }
            KeyCode::Char('v') | KeyCode::Enter | KeyCode::Esc => {
                self.leave_up_next_move_mode();
                true
            }
            _ => false,
        }
    }

    fn shift_selected_upcoming(&mut self, shift: QueueShift) {
        let Some(index) = self.upcoming_selection() else {
            self.leave_up_next_move_mode();
            return;
        };
        if let Some(index) = self.playback.shift_upcoming(index, shift) {
            self.up_next_state.select(Some(index));
        }
    }

    fn playback_error(&mut self, message: String) {
        self.playback.status = PlaybackStatus::Error;
        let mut full_message = if self.playback.diagnostics.is_empty() {
            message
        } else {
            format!("{}\n{}", self.playback.diagnostics.join("\n"), message)
        };
        if !self.playback.stream_copied
            && let Some(url) = &self.playback.stream_url
        {
            let clipboard_message = match copy_to_clipboard(url) {
                Ok(()) => "Signed stream URL copied to clipboard.".to_owned(),
                Err(error) => format!("Could not copy stream URL: {error}"),
            };
            self.playback.stream_copied = true;
            full_message.push('\n');
            full_message.push_str(&clipboard_message);
        }
        self.playback.error = Some(full_message.clone());
        self.notification = Some(Notification::error("Playback failed", full_message));
    }

    fn mark_playing(&mut self) {
        self.playback.status = PlaybackStatus::Playing;
        self.report_watch_start();
    }

    fn poll_watch_report(&mut self) {
        if !self.watch_reporting_enabled() {
            return;
        }
        let Some(tracking) = self.playback.watch_tracking.clone() else {
            return;
        };
        if !matches!(self.playback.status, PlaybackStatus::Playing) {
            return;
        }
        if self
            .last_watch_report
            .is_some_and(|last| last.elapsed() < WATCH_REPORT_INTERVAL)
        {
            return;
        }
        let Some(ytmusic) = self.ytmusic.clone() else {
            return;
        };
        let position = self.playback.position;
        self.runtime.spawn(async move {
            let _ = ytmusic.report_watch_time(&tracking, position, false).await;
        });
        self.last_watch_report = Some(Instant::now());
    }

    fn report_watch_start(&mut self) {
        if !self.watch_reporting_enabled() {
            return;
        }
        let Some(tracking) = self.playback.watch_tracking.clone() else {
            return;
        };
        let Some(ytmusic) = self.ytmusic.clone() else {
            return;
        };
        self.runtime.spawn(async move {
            let _ = ytmusic.report_playback_start(&tracking).await;
        });
        self.last_watch_report = Some(Instant::now());
    }

    fn send_final_watch_report(&mut self) {
        let Some(tracking) = self.playback.watch_tracking.take() else {
            self.last_watch_report = None;
            return;
        };
        if !self.watch_reporting_enabled() {
            self.last_watch_report = None;
            return;
        }
        let Some(ytmusic) = self.ytmusic.clone() else {
            return;
        };
        let position = self.playback.position;
        self.runtime.spawn(async move {
            let _ = ytmusic.report_watch_time(&tracking, position, true).await;
        });
        self.last_watch_report = None;
    }

    fn finalize_watch_report(&mut self) {
        if !self.watch_reporting_enabled() {
            return;
        }
        let Some(tracking) = self.playback.watch_tracking.take() else {
            return;
        };
        let Some(ytmusic) = self.ytmusic.clone() else {
            return;
        };
        let position = self.playback.position;
        self.runtime.block_on(async move {
            let _ = ytmusic.report_watch_time(&tracking, position, true).await;
        });
        self.last_watch_report = None;
    }

    fn watch_reporting_enabled(&self) -> bool {
        self.config.watch_history && self.account_identity.is_some()
    }

    fn append_playback_diagnostic(&mut self, message: String) {
        if self.playback.diagnostics.last() == Some(&message) {
            return;
        }
        self.playback.diagnostics.push(message.clone());
        if let Some(error) = &mut self.playback.error {
            error.push('\n');
            error.push_str(&message);
        }
    }

    fn previous_nav(&mut self) {
        let selected = self.nav.selected().unwrap_or_default();
        self.nav.select(Some(selected.saturating_sub(1)));
    }

    fn next_nav(&mut self) {
        let selected = self.nav.selected().unwrap_or_default();
        self.nav
            .select(Some((selected + 1).min(NAV_ITEMS.len() - 1)));
    }

    fn previous_player_tab(&mut self) {
        self.up_next_move = false;
        self.player_tab = self
            .player_tab
            .checked_sub(1)
            .unwrap_or(PLAYER_TABS.len() - 1);
    }

    fn next_player_tab(&mut self) {
        self.up_next_move = false;
        self.player_tab = (self.player_tab + 1) % PLAYER_TABS.len();
    }
}

fn sponsorblock_response_matches(
    current_video_id: Option<&str>,
    enabled: &[&str],
    response_video_id: &str,
    requested: &[String],
) -> bool {
    current_video_id == Some(response_video_id)
        && enabled
            .iter()
            .copied()
            .eq(requested.iter().map(String::as_str))
}

fn lyrics_response_matches(current_video_id: Option<&str>, response_video_id: &str) -> bool {
    current_video_id == Some(response_video_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scraper::ytmusic::UpNextTrack;

    #[test]
    fn appends_automix_after_its_seed_track() {
        let mut queue = vec![playback("playlist-first"), playback("playlist-last")];
        let automix = UpNextQueue {
            tracks: vec![
                up_next("before-seed"),
                up_next("playlist-last"),
                up_next("automix-first"),
                up_next("automix-second"),
            ],
            current_index: 1,
        };

        append_automix(&mut queue, automix);

        assert_eq!(
            queue
                .iter()
                .map(|track| track.video_id.as_str())
                .collect::<Vec<_>>(),
            [
                "playlist-first",
                "playlist-last",
                "automix-first",
                "automix-second"
            ]
        );
    }

    #[test]
    fn rejects_stale_sponsorblock_responses() {
        let requested = vec!["sponsor".to_owned()];

        assert!(!sponsorblock_response_matches(
            Some("current"),
            &["sponsor"],
            "previous",
            &requested,
        ));
        assert!(!sponsorblock_response_matches(
            Some("current"),
            &["sponsor", "intro"],
            "current",
            &requested,
        ));
        assert!(sponsorblock_response_matches(
            Some("current"),
            &["sponsor"],
            "current",
            &requested,
        ));
    }

    #[test]
    fn rejects_stale_lyrics_responses() {
        assert!(!lyrics_response_matches(Some("current"), "previous"));
        assert!(!lyrics_response_matches(None, "previous"));
        assert!(lyrics_response_matches(Some("current"), "current"));
    }

    #[test]
    fn builds_the_canonical_watch_url_for_the_playing_song() {
        assert_eq!(
            watch_url("dQw4w9WgXcQ"),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
    }

    #[test]
    fn queue_navigation_preserves_mpris_stopped_states() {
        assert!(queue_navigation_stays_stopped(&PlaybackStatus::Stopped));
        assert!(queue_navigation_stays_stopped(&PlaybackStatus::Error));
        assert!(!queue_navigation_stays_stopped(&PlaybackStatus::Playing));
        assert!(!queue_navigation_stays_stopped(&PlaybackStatus::Paused));
    }

    fn playback(video_id: &str) -> PlaybackTrack {
        playback_track(up_next(video_id))
    }

    fn up_next(video_id: &str) -> UpNextTrack {
        UpNextTrack {
            video_id: video_id.to_owned(),
            title: video_id.to_owned(),
            artist: "Artist".to_owned(),
            album: None,
            duration: None,
            art_url: None,
        }
    }
}
