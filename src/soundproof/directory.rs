use std::collections::{HashMap, HashSet};

use super::ArtistRecord;

#[derive(Clone, Debug, Default)]
pub struct ArtistDirectory {
    /// Artists from the daily dump.
    by_id: HashMap<String, ArtistRecord>,
    /// Live SoundProof server votes layered over the dump for a limited time.
    overrides: HashMap<String, ArtistRecord>,
}

impl ArtistDirectory {
    pub fn from_records(records: impl IntoIterator<Item = ArtistRecord>) -> Self {
        let mut by_id = HashMap::new();
        for record in records {
            if record.platform.as_deref().is_some_and(|p| p != "music") {
                continue;
            }
            if record.id.trim().is_empty() {
                continue;
            }
            by_id.insert(record.id.clone(), record);
        }
        Self {
            by_id,
            overrides: HashMap::new(),
        }
    }

    pub fn find_by_id(&self, id: &str) -> Option<ArtistRecord> {
        if id.is_empty() {
            return None;
        }
        self.overrides
            .get(id)
            .or_else(|| self.by_id.get(id))
            .cloned()
    }

    /// Replaces the live vote overrides, dropping any that expired or disappeared.
    pub fn sync_overrides(&mut self, records: impl IntoIterator<Item = ArtistRecord>) {
        let records = records
            .into_iter()
            .filter(|record| {
                !record.platform.as_deref().is_some_and(|p| p != "music")
                    && !record.id.trim().is_empty()
            })
            .collect::<Vec<_>>();
        let ids = records
            .iter()
            .map(|record| record.id.clone())
            .collect::<HashSet<_>>();
        self.overrides.retain(|id, _| ids.contains(id));
        for record in records {
            self.overrides.insert(record.id.clone(), record);
        }
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}
