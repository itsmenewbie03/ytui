mod api;
mod directory;
mod live;
mod loader;
mod normalize;
mod policy;
mod store;

pub use api::LiveArtistStatus;
pub use directory::ArtistDirectory;
pub use live::{LiveState, SoundProofLive};
pub use loader::SoundProofLoader;
pub use normalize::{artist_id_from_name, display_name, split_artist_credit};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoteSide {
    Human,
    Ai,
}

impl VoteSide {
    pub const fn api_value(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Ai => "ai",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Human => "Human",
            Self::Ai => "AI",
        }
    }
}

/// The artist a vote applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoteTarget {
    /// SoundProof id, used to replace the database entry with fresher votes.
    pub id: String,
    /// Name sent to the SoundProof server, which derives its own id from it.
    pub name: String,
}

impl VoteTarget {
    /// The artist the verdict is based on, or else the first artist of the credit.
    pub fn from_assessment(assessment: &ArtistAssessment, credit: Option<&str>) -> Option<Self> {
        if let Some(artist) = &assessment.artist {
            // The database name, not the credit: the server derived the id from this name.
            return Some(Self {
                id: artist.id.clone(),
                name: artist.name.clone(),
            });
        }
        let credit = credit?;
        for artist_name in split_artist_credit(credit) {
            let display = display_name(&artist_name);
            if !display.is_empty() {
                return Some(Self {
                    id: artist_id_from_name(&display),
                    name: display,
                });
            }
        }
        None
    }
}

#[derive(Clone, Debug, Default)]
pub struct SoundProofState {
    pub directory: Option<ArtistDirectory>,
    pub loading: bool,
    pub last_error: Option<String>,
    pub last_updated: Option<std::time::SystemTime>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, name: &str, human: u64, ai: u64) -> ArtistRecord {
        ArtistRecord {
            id: id.to_owned(),
            name: name.to_owned(),
            human_votes: human,
            ai_votes: ai,
            verified: false,
            platform: Some("music".to_owned()),
        }
    }

    #[test]
    fn vote_target_prefers_assessed_artist() {
        let assessment = ArtistAssessment::ai(record(
            "rakista-reimagined-ai",
            "Rakista Reimagined AI",
            0,
            2,
        ));
        let target = VoteTarget::from_assessment(&assessment, Some("Someone Else")).unwrap();
        assert_eq!(target.id, "rakista-reimagined-ai");
        assert_eq!(target.name, "Rakista Reimagined AI");
    }

    #[test]
    fn vote_target_falls_back_to_first_credit() {
        let target =
            VoteTarget::from_assessment(&ArtistAssessment::unknown(), Some("A, B & C")).unwrap();
        assert_eq!(target.id, "a");
        assert_eq!(target.name, "A");
        assert!(VoteTarget::from_assessment(&ArtistAssessment::unknown(), Some("   ")).is_none());
    }

    #[test]
    fn server_votes_replace_dump_entry() {
        let mut directory = ArtistDirectory::from_records(vec![record("a", "A", 0, 5)]);
        let status = LiveArtistStatus {
            human_votes: 6,
            ai_votes: 0,
            verified: false,
            my_vote: Some(VoteSide::Human),
        };
        let target = VoteTarget {
            id: "a".to_owned(),
            name: "A".to_owned(),
        };
        directory.sync_overrides([status.to_record(&target)]);
        let assessment = AiDetectionPolicy::default().assess_credit(Some(&directory), Some("A"));
        assert_eq!(assessment.status, ArtistStatus::Human);

        // Dropping the override, such as when it expires, falls back to the dump.
        directory.sync_overrides(Vec::new());
        let assessment = AiDetectionPolicy::default().assess_credit(Some(&directory), Some("A"));
        assert_eq!(assessment.status, ArtistStatus::Ai);
    }
}
