use std::collections::HashMap;

use super::ArtistRecord;

#[derive(Clone, Debug, Default)]
pub struct ArtistDirectory {
    by_id: HashMap<String, ArtistRecord>,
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
        Self { by_id }
    }

    pub fn find_by_id(&self, id: &str) -> Option<ArtistRecord> {
        if id.is_empty() {
            return None;
        }
        self.by_id.get(id).cloned()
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
