//! Answers of Spotify that are kept as files, so pages are there at once and
//! also without a good connection.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{de::DeserializeOwned, Serialize};

use crate::platform;

const MOST_BYTES: u64 = 60 * 1024 * 1024;

fn dir() -> PathBuf {
    platform::settings_path().with_file_name("pages")
}

fn path(dir: &Path, key: &str) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    // What an older version wrote may look different.
    (env!("CARGO_PKG_VERSION"), key).hash(&mut hasher);
    dir.join(format!("{:016x}.json", hasher.finish()))
}

fn read(path: &Path) -> Option<(Vec<u8>, Duration)> {
    let bytes = std::fs::read(path).ok()?;
    let written = std::fs::metadata(path).ok()?.modified().ok()?;
    let age = SystemTime::now().duration_since(written);
    // Unknown ages are old ones, as after the clock was changed.
    Some((bytes, age.unwrap_or(Duration::MAX)))
}

fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let new = path.with_extension("new");
    std::fs::write(&new, bytes)?;
    std::fs::rename(new, path)
}

/// What is kept under this name, and since when. Blocking.
pub fn get<T: DeserializeOwned>(key: &str) -> Option<(T, Duration)> {
    let (bytes, age) = read(&path(&dir(), key))?;
    Some((serde_json::from_slice(&bytes).ok()?, age))
}

/// Keeps a value. Returns whether it differs from the last one. Blocking.
pub fn put(key: &str, value: &impl Serialize) -> bool {
    let path = path(&dir(), key);
    let Ok(bytes) = serde_json::to_vec(value) else {
        return true;
    };
    let same = std::fs::read(&path).is_ok_and(|old| old == bytes);
    if let Err(e) = write(&path, &bytes) {
        log::warn!("cannot keep a page: {e}");
    }
    !same
}

/// Removes the oldest files if there are too many. Blocking.
pub fn tidy() {
    crate::artwork::tidy(&dir(), &[], MOST_BYTES);
}

/// Someone else may sign in.
pub fn clear() {
    if let Err(e) = std::fs::remove_dir_all(dir()) {
        log::debug!("no pages to remove: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_files() {
        let dir =
            std::env::temp_dir().join(format!("spotidownloader-pages-{}", std::process::id()));
        let (a, b) = (path(&dir, "a"), path(&dir, "b"));
        assert_ne!(a, b);
        assert!(read(&a).is_none());
        write(&a, b"[1]").unwrap();
        let (bytes, age) = read(&a).unwrap();
        assert_eq!(bytes, b"[1]");
        assert!(age < Duration::from_secs(60));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
