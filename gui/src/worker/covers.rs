//! Where covers are kept as files.

use std::path::PathBuf;

use super::PLAYER_COVER;
use crate::artwork::Artwork;
use crate::{artwork, platform};

/// Small copies of the covers in the library.
/// Where a copy of this cover is, if it was shown before.
pub fn cover_file(url: &str, size: u32) -> PathBuf {
    artwork::cached(&covers_dir(), url, size)
}

/// A copy of this cover that is there, whatever its size.
pub fn any_cover_file(url: &str) -> Option<PathBuf> {
    let sizes = [
        crate::covers::ROW,
        crate::covers::CARD,
        crate::covers::CARD / 2,
        PLAYER_COVER,
    ];
    let mut files = sizes.into_iter().map(|size| cover_file(url, size));
    files.find(|file| file.exists())
}

pub(super) fn covers_dir() -> PathBuf {
    platform::settings_path().with_file_name("covers")
}

pub(super) async fn load_artwork(url: Option<String>, size: u32) -> Option<Artwork> {
    let url = url?;
    let loaded =
        tokio::task::spawn_blocking(move || artwork::load_cached(&covers_dir(), &url, size)).await;
    match loaded.ok()? {
        Ok(art) => Some(art),
        Err(e) => {
            log::warn!("cannot load a cover: {e}");
            None
        }
    }
}
