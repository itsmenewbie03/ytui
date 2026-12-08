use super::{ArtistDirectory, ArtistRecord};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const DUMP_URL: &str =
    "https://raw.githubusercontent.com/NuclearBlox/SoundProof-Dumps/main/data/artists.json";
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(60 * 60);

#[derive(Clone)]
pub struct SoundProofStore {
    cache_path: PathBuf,
}

pub struct LoadedDump {
    pub directory: ArtistDirectory,
    pub modified: Option<SystemTime>,
}

impl SoundProofStore {
    pub fn new() -> Result<Self, String> {
        let base = dirs::data_dir()
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })
            .ok_or_else(|| "could not determine data directory for SoundProof cache".to_owned())?;
        Ok(Self {
            cache_path: base.join("ytui").join("soundproof").join("artists.json"),
        })
    }

    #[allow(dead_code)]
    pub fn cache_path(&self) -> &Path {
        &self.cache_path
    }

    pub fn load_cached(&self) -> Result<Option<LoadedDump>, String> {
        let bytes = match fs::read(&self.cache_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(format!(
                    "could not read SoundProof cache {}: {error}",
                    self.cache_path.display()
                ));
            }
        };
        let modified = fs::metadata(&self.cache_path)
            .ok()
            .and_then(|m| m.modified().ok());
        let directory = parse_dump(&bytes)?;
        Ok(Some(LoadedDump {
            directory,
            modified,
        }))
    }

    pub fn is_refresh_due(&self, now: SystemTime) -> bool {
        match fs::metadata(&self.cache_path).and_then(|m| m.modified()) {
            Ok(modified) => now
                .duration_since(modified)
                .map(|age| age >= REFRESH_INTERVAL)
                .unwrap_or(true),
            Err(_) => true,
        }
    }

    pub fn retry_after(now: SystemTime) -> SystemTime {
        now + RETRY_INTERVAL
    }

    pub async fn download(&self) -> Result<LoadedDump, String> {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .user_agent(concat!("ytui/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("could not create SoundProof HTTP client: {e}"))?;
        let response = client
            .get(DUMP_URL)
            .send()
            .await
            .map_err(|e| format!("SoundProof dump download failed: {e}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "SoundProof dump download failed: HTTP {}",
                response.status()
            ));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|e| format!("could not read SoundProof dump: {e}"))?;
        let directory = parse_dump(&bytes)?;
        self.write_cache(&bytes)?;
        Ok(LoadedDump {
            directory,
            modified: Some(SystemTime::now()),
        })
    }

    fn write_cache(&self, bytes: &[u8]) -> Result<(), String> {
        let Some(parent) = self.cache_path.parent() else {
            return Err("SoundProof cache path has no parent".to_owned());
        };
        fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
        let tmp = self.cache_path.with_extension("json.download");
        let mut file = fs::File::create(&tmp)
            .map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &self.cache_path)
            .map_err(|e| format!("could not replace {}: {e}", self.cache_path.display()))
    }
}

pub fn parse_dump(bytes: &[u8]) -> Result<ArtistDirectory, String> {
    match serde_json::from_slice::<Vec<ArtistRecord>>(bytes) {
        Ok(records) => Ok(ArtistDirectory::from_records(records)),
        Err(error) => {
            let Ok(values) = serde_json::from_slice::<Vec<serde_json::Value>>(bytes) else {
                return Err(format!("malformed SoundProof dump: {error}"));
            };
            let records = values
                .into_iter()
                .filter_map(|value| serde_json::from_value::<ArtistRecord>(value).ok())
                .collect::<Vec<_>>();
            if records.is_empty() {
                Err(format!("malformed SoundProof dump: {error}"))
            } else {
                Ok(ArtistDirectory::from_records(records))
            }
        }
    }
}
