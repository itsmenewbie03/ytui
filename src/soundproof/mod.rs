mod directory;
mod loader;
mod normalize;
mod policy;
mod store;

pub use directory::ArtistDirectory;
pub use loader::SoundProofLoader;
pub use normalize::{artist_id_from_name, split_artist_credit};
pub use policy::{AiDetectionPolicy, status_label};
pub use store::SoundProofStore;

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ArtistRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub human_votes: u64,
    #[serde(default)]
    pub ai_votes: u64,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub platform: Option<String>,
}

impl ArtistRecord {
    pub fn total_votes(&self) -> u64 {
        self.human_votes.saturating_add(self.ai_votes)
    }

    pub fn ai_vote_percent(&self) -> u8 {
        let total = self.total_votes();
        match total {
            0 => 0,
            total => ((self.ai_votes.saturating_mul(100) + total / 2) / total).min(100) as u8,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtistStatus {
    Ai,
    Human,
    Unknown,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtistAssessment {
    pub status: ArtistStatus,
    pub artist: Option<ArtistRecord>,
}

impl ArtistAssessment {
    pub fn unavailable() -> Self {
        Self {
            status: ArtistStatus::Unavailable,
            artist: None,
        }
    }

    pub fn unknown() -> Self {
        Self {
            status: ArtistStatus::Unknown,
            artist: None,
        }
    }

    pub fn ai(artist: ArtistRecord) -> Self {
        Self {
            status: ArtistStatus::Ai,
            artist: Some(artist),
        }
    }

    pub fn human(artist: ArtistRecord) -> Self {
        Self {
            status: ArtistStatus::Human,
            artist: Some(artist),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SoundProofState {
    pub directory: Option<ArtistDirectory>,
    pub loading: bool,
    pub last_error: Option<String>,
    pub last_updated: Option<std::time::SystemTime>,
}
