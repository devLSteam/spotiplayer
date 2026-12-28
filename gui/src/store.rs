//! Keeps the library between two starts.

use std::path::Path;

use serde::{Deserialize, Serialize};
use spotidownloader_core::browse::Link;
use spotidownloader_core::{Error, Job, Known, Offer, Result};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedCollection {
    pub uri: String,
    pub kind: String,
    pub title: String,
    pub artist: String,
    pub info: String,
    pub cover_url: Option<String>,
    pub tint: [u8; 3],
    pub tracks: Vec<SavedTrack>,
    /// Seconds since 1970. This and what follows is new in 2.0.
    #[serde(default)]
    pub added_at: i64,
    #[serde(default)]
    pub about: String,
    /// New songs are downloaded without asking.
    #[serde(default)]
    pub follow: bool,
    #[serde(default)]
    pub editable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedTrack {
    pub job: Job,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: String,
    pub cover_url: Option<String>,
    pub offer: Option<Offer>,
    /// Missing in libraries of older versions.
    #[serde(default)]
    pub known: Option<Known>,
    pub done: bool,
    pub detail: String,
    pub file: String,
    #[serde(default)]
    pub links: Option<Links>,
}

/// Where a track comes from, and more about it if it is an episode.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Links {
    pub album: Option<Link>,
    pub artists: Vec<Link>,
    #[serde(default)]
    pub about: String,
    #[serde(default)]
    pub date: i64,
}

/// What cannot be read is left out.
pub fn load(path: &Path) -> Vec<SavedCollection> {
    let values: Vec<serde_json::Value> = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let read = |value| match serde_json::from_value(value) {
        Ok(collection) => Some(collection),
        Err(e) => {
            log::warn!("cannot restore a collection: {e}");
            None
        }
    };
    values.into_iter().filter_map(read).collect()
}

pub fn save(path: &Path, library: &[SavedCollection]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_vec(library).map_err(|e| Error::Other(e.to_string()))?;
    // Renaming keeps the old one if the app is ended while writing.
    let new = path.with_extension("new");
    std::fs::write(&new, text)?;
    Ok(std::fs::rename(new, path)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_can_be_read() {
        let dir = std::env::temp_dir().join(format!("spotidownloader-lib-{}", std::process::id()));
        let path = dir.join("sub/library.json");
        assert!(load(&path).is_empty());
        let track = r#"{"job":{"uri":"spotify:track:4cOdK2wGLETKBW3PvgPWqT","subdir":null,
            "numbered":false,"cover_url":null},"title":"T","artist":"","album":"","duration":"1:01",
            "cover_url":null,"offer":null,"done":true,"detail":"OGG","file":"T.ogg"}"#;
        let collection = format!(
            r#"{{"uri":"u","kind":"Track","title":"T","artist":"","info":"","cover_url":null,
            "tint":[1,2,3],"tracks":[{track}]}}"#
        );
        let library = vec![serde_json::from_str(&collection).unwrap()];
        save(&path, &library).unwrap();
        let again = load(&path);
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].tracks[0].file, "T.ogg");
        std::fs::write(&path, format!("[{collection},{{\"uri\":5}}]")).unwrap();
        assert_eq!(load(&path).len(), 1);
        std::fs::write(&path, "garbage").unwrap();
        assert!(load(&path).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
