use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

const DEFAULT_ACCENT: &str = "Sky";

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniPlayerLayout {
    #[default]
    Standard,
    Compact,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
pub struct SoundProofConfig {
    pub enabled: bool,
    pub auto_skip: bool,
    pub min_ai_percent: u8,
    pub min_votes: u32,
    pub show_toast_on_skip: bool,
}

impl Default for SoundProofConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_skip: false,
            min_ai_percent: 50,
            min_votes: 1,
            show_toast_on_skip: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
pub struct AutomixConfig {
    pub enabled: bool,
    pub blend_bars: u8,
    pub fallback_seconds: u8,
    pub bass_swap: bool,
    pub tempo_ramp_seconds: u8,
    pub vocal_separation: bool,
    /// Reconstruct vocal/instrumental stems for the overlap. Expensive and
    /// deliberately opt-in; normal Automix remains the fallback.
    pub stemmed_transitions: bool,
}

impl Default for AutomixConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            blend_bars: 8,
            fallback_seconds: 12,
            bass_swap: true,
            tempo_ramp_seconds: 10,
            vocal_separation: true,
            stemmed_transitions: false,
        }
    }
}

impl AutomixConfig {
    pub fn cycle_blend_bars(&mut self) {
        self.blend_bars = match self.blend_bars {
            0..=4 => 8,
            5..=8 => 16,
            9..=16 => 32,
            _ => 4,
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SponsorBlockCategory {
    Sponsor,
    SelfPromotion,
    ExclusiveAccess,
    Interaction,
    Intro,
    Outro,
    Preview,
    MusicOfftopic,
    Filler,
}

impl SponsorBlockCategory {
    pub const ALL: [Self; 9] = [
        Self::Sponsor,
        Self::SelfPromotion,
        Self::ExclusiveAccess,
        Self::Interaction,
        Self::Intro,
        Self::Outro,
        Self::Preview,
        Self::MusicOfftopic,
        Self::Filler,
    ];

    pub const fn api_name(self) -> &'static str {
        match self {
            Self::Sponsor => "sponsor",
            Self::SelfPromotion => "selfpromo",
            Self::ExclusiveAccess => "exclusive_access",
            Self::Interaction => "interaction",
            Self::Intro => "intro",
            Self::Outro => "outro",
            Self::Preview => "preview",
            Self::MusicOfftopic => "music_offtopic",
            Self::Filler => "filler",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Sponsor => "Sponsor",
            Self::SelfPromotion => "Unpaid / Self Promotion",
            Self::ExclusiveAccess => "Exclusive Access",
            Self::Interaction => "Interaction Reminder (Subscribe)",
            Self::Intro => "Intermission / Intro Animation",
            Self::Outro => "Endcards / Credits",
            Self::Preview => "Preview / Recap",
            Self::MusicOfftopic => "Music: Non-Music Section",
            Self::Filler => "Tangent / Jokes",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
pub struct SponsorBlockConfig {
    pub sponsor: bool,
    pub self_promotion: bool,
    pub exclusive_access: bool,
    pub interaction: bool,
    pub intro: bool,
    pub outro: bool,
    pub preview: bool,
    pub music_offtopic: bool,
    pub filler: bool,
}

impl SponsorBlockConfig {
    pub fn is_enabled(&self, category: SponsorBlockCategory) -> bool {
        match category {
            SponsorBlockCategory::Sponsor => self.sponsor,
            SponsorBlockCategory::SelfPromotion => self.self_promotion,
            SponsorBlockCategory::ExclusiveAccess => self.exclusive_access,
            SponsorBlockCategory::Interaction => self.interaction,
            SponsorBlockCategory::Intro => self.intro,
            SponsorBlockCategory::Outro => self.outro,
            SponsorBlockCategory::Preview => self.preview,
            SponsorBlockCategory::MusicOfftopic => self.music_offtopic,
            SponsorBlockCategory::Filler => self.filler,
        }
    }

    pub fn toggle(&mut self, category: SponsorBlockCategory) {
        let enabled = match category {
            SponsorBlockCategory::Sponsor => &mut self.sponsor,
            SponsorBlockCategory::SelfPromotion => &mut self.self_promotion,
            SponsorBlockCategory::ExclusiveAccess => &mut self.exclusive_access,
            SponsorBlockCategory::Interaction => &mut self.interaction,
            SponsorBlockCategory::Intro => &mut self.intro,
            SponsorBlockCategory::Outro => &mut self.outro,
            SponsorBlockCategory::Preview => &mut self.preview,
            SponsorBlockCategory::MusicOfftopic => &mut self.music_offtopic,
            SponsorBlockCategory::Filler => &mut self.filler,
        };
        *enabled = !*enabled;
    }

    pub fn enabled_categories(&self) -> Vec<&'static str> {
        SponsorBlockCategory::ALL
            .into_iter()
            .filter(|category| self.is_enabled(*category))
            .map(SponsorBlockCategory::api_name)
            .collect()
    }

    pub fn enabled_count(&self) -> usize {
        SponsorBlockCategory::ALL
            .into_iter()
            .filter(|category| self.is_enabled(*category))
            .count()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    pub accent: String,
    pub watch_history: bool,
    pub mini_player_layout: MiniPlayerLayout,
    pub sponsorblock: SponsorBlockConfig,
    pub soundproof: SoundProofConfig,
    pub automix: AutomixConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            accent: DEFAULT_ACCENT.to_owned(),
            watch_history: false,
            mini_player_layout: MiniPlayerLayout::Standard,
            sponsorblock: SponsorBlockConfig::default(),
            soundproof: SoundProofConfig::default(),
            automix: AutomixConfig::default(),
        }
    }
}

impl Config {
    pub fn load() -> Result<Self, String> {
        let path = config_path()?;
        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(format!("could not read {}: {error}", path.display())),
        };
        toml::from_str(&contents)
            .map_err(|error| format!("could not parse {}: {error}", path.display()))
    }

    pub fn save(&self) -> Result<(), String> {
        let path = config_path()?;
        let directory = path
            .parent()
            .ok_or_else(|| "configuration path has no parent directory".to_owned())?;
        fs::create_dir_all(directory)
            .map_err(|error| format!("could not create {}: {error}", directory.display()))?;
        let contents = toml::to_string_pretty(self)
            .map_err(|error| format!("could not serialize configuration: {error}"))?;
        let temporary_path = path.with_extension("toml.tmp");
        fs::write(&temporary_path, contents)
            .map_err(|error| format!("could not write {}: {error}", temporary_path.display()))?;
        fs::rename(&temporary_path, &path)
            .map_err(|error| format!("could not replace {}: {error}", path.display()))
    }
}

pub struct Credentials {
    cookie: String,
}

impl Credentials {
    pub fn load() -> Result<Option<Self>, String> {
        let path = credentials_path()?;
        let cookie = match fs::read_to_string(&path) {
            Ok(cookie) => cookie,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("could not read {}: {error}", path.display())),
        };
        normalize_cookie(&cookie).map(|cookie| Some(Self { cookie }))
    }

    pub fn new(cookie: &str) -> Result<Self, String> {
        normalize_cookie(cookie).map(|cookie| Self { cookie })
    }

    pub fn from_netscape_file(path: &str) -> Result<Self, String> {
        let trimmed = path.trim_start();
        if path.contains(['\r', '\n', '\t'])
            || trimmed.starts_with("# HTTP Cookie File")
            || trimmed.starts_with("# Netscape HTTP Cookie File")
        {
            return Err("enter the path to cookies.txt, not its contents".to_owned());
        }
        let path = expand_home(path)?;
        let contents = fs::read_to_string(&path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        parse_netscape_cookies(&contents).map(|cookie| Self { cookie })
    }

    pub fn cookie(&self) -> &str {
        &self.cookie
    }

    pub fn save(&self) -> Result<(), String> {
        let path = credentials_path()?;
        let directory = path
            .parent()
            .ok_or_else(|| "credentials path has no parent directory".to_owned())?;
        fs::create_dir_all(directory)
            .map_err(|error| format!("could not create {}: {error}", directory.display()))?;
        let temporary_path = path.with_extension("tmp");
        write_private_file(&temporary_path, self.cookie.as_bytes())?;
        fs::rename(&temporary_path, &path)
            .map_err(|error| format!("could not replace {}: {error}", path.display()))?;
        set_private_permissions(&path)
    }

    pub fn remove() -> Result<(), String> {
        let path = credentials_path()?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("could not remove {}: {error}", path.display())),
        }
    }
}

fn normalize_cookie(input: &str) -> Result<String, String> {
    if input.contains(['\r', '\n']) {
        return Err("cookie must be a single request-header line".to_owned());
    }
    let mut cookie = input.trim();
    if cookie
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cookie:"))
    {
        cookie = cookie[7..].trim();
    }
    if cookie.is_empty() {
        return Err("cookie cannot be empty".to_owned());
    }
    if cookie.len() > 16 * 1024 {
        return Err("cookie exceeds the 16 KiB limit".to_owned());
    }
    let has_sapisid = cookie.split(';').any(|part| {
        part.split_once('=')
            .is_some_and(|(name, value)| name.trim() == "SAPISID" && !value.trim().is_empty())
    });
    if !has_sapisid {
        return Err("cookie is missing SAPISID".to_owned());
    }
    Ok(cookie.to_owned())
}

fn parse_netscape_cookies(input: &str) -> Result<String, String> {
    let header = input
        .lines()
        .next()
        .map(|line| line.trim_start_matches('\u{feff}'));
    if !matches!(
        header,
        Some("# HTTP Cookie File" | "# Netscape HTTP Cookie File")
    ) {
        return Err("file is not a Netscape cookies.txt export".to_owned());
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("system clock is before the Unix epoch: {error}"))?
        .as_secs();
    let mut cookies = Vec::new();

    for (index, line) in input.lines().enumerate().skip(1) {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || (line.starts_with('#') && !line.starts_with("#HttpOnly_")) {
            continue;
        }
        let fields = line.splitn(7, '\t').collect::<Vec<_>>();
        if fields.len() != 7 {
            return Err(format!(
                "invalid Netscape cookie record on line {}",
                index + 1
            ));
        }

        let domain = fields[0]
            .strip_prefix("#HttpOnly_")
            .unwrap_or(fields[0])
            .trim_start_matches('.')
            .to_ascii_lowercase();
        if domain != "music.youtube.com" && !"music.youtube.com".ends_with(&format!(".{domain}")) {
            continue;
        }
        if fields[2] != "/" && !"/youtubei/v1/browse".starts_with(fields[2]) {
            continue;
        }
        let expires = parse_cookie_expiration(fields[4], index + 1)?;
        if expires != 0 && expires <= now {
            continue;
        }
        if fields[5].is_empty() {
            return Err(format!("cookie name is empty on line {}", index + 1));
        }
        cookies.push(format!("{}={}", fields[5], fields[6]));
    }

    normalize_cookie(&cookies.join("; "))
}

fn parse_cookie_expiration(value: &str, line: usize) -> Result<u64, String> {
    let (seconds, fraction) = value
        .split_once('.')
        .map_or((value, None), |(seconds, fraction)| {
            (seconds, Some(fraction))
        });
    if fraction.is_some_and(|fraction| {
        fraction.is_empty() || !fraction.chars().all(|character| character.is_ascii_digit())
    }) {
        return Err(format!("invalid cookie expiration on line {line}"));
    }
    seconds
        .parse::<u64>()
        .map_err(|_| format!("invalid cookie expiration on line {line}"))
}

fn expand_home(input: &str) -> Result<PathBuf, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("cookie file path cannot be empty".to_owned());
    }
    if input == "~" {
        return env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is not available for ~ expansion".to_owned());
    }
    if let Some(relative) = input.strip_prefix("~/") {
        return env::var_os("HOME")
            .map(|home| Path::new(&home).join(relative))
            .ok_or_else(|| "HOME is not available for ~ expansion".to_owned());
    }
    Ok(PathBuf::from(input))
}

fn credentials_path() -> Result<PathBuf, String> {
    Ok(config_directory()?.join("credentials"))
}

fn write_private_file(path: &PathBuf, contents: &[u8]) -> Result<(), String> {
    let mut options = fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(path)
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    file.write_all(contents)
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    set_private_permissions(path)
}

fn set_private_permissions(path: &PathBuf) -> Result<(), String> {
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("could not secure {}: {error}", path.display()))?;
    Ok(())
}

fn config_path() -> Result<PathBuf, String> {
    Ok(config_directory()?.join("config.toml"))
}

fn config_directory() -> Result<PathBuf, String> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or_else(|| "neither XDG_CONFIG_HOME nor HOME is available".to_owned())?;
    Ok(base.join("ytui"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_use_defaults() {
        let config = toml::from_str::<Config>("").expect("empty config should use defaults");
        assert_eq!(config.accent, DEFAULT_ACCENT);
        assert!(!config.watch_history, "watch history should be opt-in");
        assert_eq!(config.mini_player_layout, MiniPlayerLayout::Standard);
        assert_eq!(config.sponsorblock, SponsorBlockConfig::default());
        assert_eq!(config.soundproof, SoundProofConfig::default());
        assert_eq!(config.automix, AutomixConfig::default());
    }

    #[test]
    fn partial_automix_settings_use_defaults() {
        let config = toml::from_str::<Config>("[automix]\nenabled = true\nblend_bars = 16")
            .expect("partial automix settings should parse");

        assert!(config.automix.enabled);
        assert_eq!(config.automix.blend_bars, 16);
        assert!(config.automix.bass_swap);
        assert!(config.automix.vocal_separation);
        assert!(!config.automix.stemmed_transitions);
        assert_eq!(config.automix.fallback_seconds, 12);
        assert_eq!(config.automix.tempo_ramp_seconds, 10);
    }

    #[test]
    fn blend_bars_cycle_visits_the_ui_options() {
        let mut automix = AutomixConfig::default();
        let mut seen = Vec::new();
        for _ in 0..4 {
            automix.cycle_blend_bars();
            seen.push(automix.blend_bars);
        }
        assert_eq!(seen, [16, 32, 4, 8]);
    }

    #[test]
    fn partial_soundproof_settings_use_defaults() {
        let config = toml::from_str::<Config>("[soundproof]\nenabled = true")
            .expect("partial soundproof settings should parse");
        assert!(config.soundproof.enabled);
        assert!(!config.soundproof.auto_skip);
        assert_eq!(config.soundproof.min_ai_percent, 50);
        assert_eq!(config.soundproof.min_votes, 1);
    }

    #[test]
    fn partial_sponsorblock_settings_use_defaults() {
        let config = toml::from_str::<Config>("[sponsorblock]\nsponsor = true")
            .expect("partial SponsorBlock settings should parse");

        assert!(config.sponsorblock.sponsor);
        assert!(!config.sponsorblock.intro);
        assert_eq!(config.sponsorblock.enabled_categories(), ["sponsor"]);
    }

    #[test]
    fn serializes_stable_sponsorblock_field_names() {
        let mut config = Config::default();
        config
            .sponsorblock
            .toggle(SponsorBlockCategory::SelfPromotion);
        config
            .sponsorblock
            .toggle(SponsorBlockCategory::MusicOfftopic);

        let serialized = toml::to_string(&config).expect("config should serialize");

        assert!(serialized.contains("[sponsorblock]"));
        assert!(serialized.contains("self_promotion = true"));
        assert!(serialized.contains("music_offtopic = true"));
    }

    #[test]
    fn parses_compact_mini_player_layout() {
        let config = toml::from_str::<Config>("mini_player_layout = \"compact\"")
            .expect("compact layout should parse");

        assert_eq!(config.mini_player_layout, MiniPlayerLayout::Compact);
    }

    #[test]
    fn ignores_retired_visualizer_setting() {
        toml::from_str::<Config>("visualizer_style = \"mirrored_wave\"")
            .expect("configs from the visualizer experiment should still load");
    }

    #[test]
    fn normalizes_cookie_header() {
        let cookie = normalize_cookie(" Cookie: SID=abc; SAPISID=secret ")
            .expect("valid cookie should normalize");
        assert_eq!(cookie, "SID=abc; SAPISID=secret");
    }

    #[test]
    fn rejects_cookie_without_sapisid() {
        assert_eq!(
            normalize_cookie("SID=abc").unwrap_err(),
            "cookie is missing SAPISID"
        );
    }

    #[test]
    fn converts_netscape_youtube_cookies_to_header() {
        let input = concat!(
            "# Netscape HTTP Cookie File\n",
            ".youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc\n",
            "#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t9999999999.123\tSAPISID\tsecret\n",
            ".google.com\tTRUE\t/\tTRUE\t0\tNID\tignored\n",
            "www.youtube.com\tFALSE\t/\tTRUE\t0\tOTHER\tignored\n",
        );

        let cookie = parse_netscape_cookies(input).expect("valid export should parse");

        assert_eq!(cookie, "SID=abc; SAPISID=secret");
    }

    #[test]
    fn rejects_non_netscape_cookie_file() {
        assert_eq!(
            parse_netscape_cookies("SAPISID=secret").unwrap_err(),
            "file is not a Netscape cookies.txt export"
        );
    }

    #[test]
    fn rejects_pasted_netscape_contents_as_file_path() {
        let result = Credentials::from_netscape_file(
            "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tsecret",
        );
        let error = match result {
            Ok(_) => panic!("pasted contents should not be treated as a path"),
            Err(error) => error,
        };

        assert_eq!(error, "enter the path to cookies.txt, not its contents");
    }

    #[test]
    fn rejects_netscape_export_without_applicable_sapisid() {
        let input = concat!(
            "# HTTP Cookie File\n",
            ".youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc\n",
            "www.youtube.com\tFALSE\t/\tTRUE\t0\tSAPISID\tsecret\n",
        );

        assert_eq!(
            parse_netscape_cookies(input).unwrap_err(),
            "cookie is missing SAPISID"
        );
    }
}
