//! What stands on top of the library, and what does not count for the taste
//! of the user.

use librespot_protocol::collection2v2::CollectionItem;

use crate::client::Client;
use crate::error::Result;
use crate::uri::LIKED_SONGS;

const PINS: &str = "ylpin";
const IGNORED: &str = "ignoreinrecs";
/// What Spotify calls the Liked Songs here.
const LIKED: &str = "spotify:collection";

fn to_spotify(uri: &str) -> &str {
    match uri {
        LIKED_SONGS => LIKED,
        uri => uri,
    }
}

fn from_spotify(uri: &str) -> String {
    match uri.strip_prefix("pl:").unwrap_or(uri) {
        LIKED => LIKED_SONGS.into(),
        uri => uri.into(),
    }
}

fn item(uri: &str, on: bool, time: i64) -> CollectionItem {
    CollectionItem {
        uri: to_spotify(uri).into(),
        added_at: time as _,
        is_removed: !on,
        ..Default::default()
    }
}

impl Client {
    async fn addresses(&self, set: &str) -> Result<Vec<String>> {
        let mut items = self.collection(set).await?;
        items.sort_by_key(|item| std::cmp::Reverse(item.added_at));
        Ok(items.iter().map(|item| from_spotify(&item.uri)).collect())
    }

    async fn put(&self, set: &str, uri: &str, on: bool) -> Result<()> {
        let items = vec![item(uri, on, crate::browse::now())];
        self.session.spclient().write_collection(set, items).await?;
        Ok(())
    }

    /// What is pinned, the latest first.
    pub async fn pins(&self) -> Result<Vec<String>> {
        self.addresses(PINS).await
    }

    pub async fn set_pinned(&self, uri: &str, pinned: bool) -> Result<()> {
        self.put(PINS, uri, pinned).await
    }

    /// Playlists that do not count when Spotify suggests music.
    pub async fn ignored(&self) -> Result<Vec<String>> {
        self.addresses(IGNORED).await
    }

    pub async fn set_ignored(&self, uri: &str, ignored: bool) -> Result<()> {
        self.put(IGNORED, uri, ignored).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_the_liked_songs() {
        assert_eq!(item(LIKED_SONGS, true, 1).uri, LIKED);
        assert_eq!(from_spotify(LIKED), LIKED_SONGS);
        assert_eq!(from_spotify("pl:spotify:playlist:1"), "spotify:playlist:1");
        assert!(item("spotify:playlist:1", false, 1).is_removed);
    }
}
