use super::{
    ArtistAssessment, ArtistDirectory, ArtistRecord, ArtistStatus, artist_id_from_name,
    split_artist_credit,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiDetectionPolicy {
    pub minimum_ai_percent: u8,
    pub minimum_votes: u64,
}

impl Default for AiDetectionPolicy {
    fn default() -> Self {
        Self {
            minimum_ai_percent: 50,
            minimum_votes: 1,
        }
    }
}

impl AiDetectionPolicy {
    pub fn is_ai(self, artist: &ArtistRecord) -> bool {
        let total = artist.total_votes();
        if total < self.minimum_votes {
            return false;
        }
        artist.ai_votes.saturating_mul(100) >= self.minimum_ai_percent as u64 * total
    }

    pub fn assess_credit(
        self,
        directory: Option<&ArtistDirectory>,
        credit: Option<&str>,
    ) -> ArtistAssessment {
        let Some(directory) = directory else {
            return ArtistAssessment::unavailable();
        };
        let Some(credit) = credit.map(str::trim).filter(|c| !c.is_empty()) else {
            return ArtistAssessment::unknown();
        };

        if let Some(record) = directory.find_by_id(&artist_id_from_name(credit)) {
            return self.classify(record);
        }

        let parts = split_artist_credit(credit);
        if parts.is_empty() {
            return ArtistAssessment::unknown();
        }

        let mut listed: Vec<ArtistRecord> = Vec::new();
        for part in &parts {
            if let Some(record) = directory.find_by_id(&artist_id_from_name(part)) {
                listed.push(record);
            }
        }

        if listed.is_empty() {
            return ArtistAssessment::unknown();
        }

        for record in &listed {
            if self.is_ai(record) {
                return ArtistAssessment::ai(record.clone());
            }
        }

        ArtistAssessment::human(listed.remove(0))
    }

    fn classify(self, record: ArtistRecord) -> ArtistAssessment {
        if self.is_ai(&record) {
            ArtistAssessment::ai(record)
        } else {
            ArtistAssessment::human(record)
        }
    }
}

pub fn status_label(status: ArtistStatus) -> &'static str {
    match status {
        ArtistStatus::Ai => "AI",
        ArtistStatus::Human => "Human",
        ArtistStatus::Unknown => "No data",
        ArtistStatus::Unavailable => "Unavailable",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::soundproof::ArtistRecord;

    fn record(id: &str, name: &str, human: u64, ai: u64, verified: bool) -> ArtistRecord {
        ArtistRecord {
            id: id.to_owned(),
            name: name.to_owned(),
            human_votes: human,
            ai_votes: ai,
            verified,
            platform: Some("music".to_owned()),
        }
    }

    #[test]
    fn policy_respects_threshold_and_min_votes() {
        let policy = AiDetectionPolicy {
            minimum_ai_percent: 50,
            minimum_votes: 3,
        };
        assert!(!policy.is_ai(&record("a", "A", 1, 1, false)));
        assert!(policy.is_ai(&record("a", "A", 1, 2, false)));
        assert!(!policy.is_ai(&record("a", "A", 2, 1, false)));
    }

    #[test]
    fn any_ai_artist_marks_credit_ai() {
        let dir = ArtistDirectory::from_records(vec![
            record("human", "Human", 5, 0, true),
            record("ai-act", "AI Act", 0, 5, false),
        ]);
        let assessment =
            AiDetectionPolicy::default().assess_credit(Some(&dir), Some("Human, AI Act"));
        assert_eq!(assessment.status, ArtistStatus::Ai);
        assert_eq!(assessment.artist.unwrap().id, "ai-act");
    }

    #[test]
    fn whole_credit_lookup_preferred() {
        let dir = ArtistDirectory::from_records(vec![
            record("honey", "Honey", 0, 5, false),
            record("honey-&-buck", "Honey & Buck", 5, 0, false),
        ]);
        let assessment =
            AiDetectionPolicy::default().assess_credit(Some(&dir), Some("Honey & Buck"));
        assert_eq!(assessment.status, ArtistStatus::Human);
    }
}
