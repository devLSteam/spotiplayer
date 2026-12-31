//! What may be handed to other players in the network. Only music from YouTube
//! Music and the user's own files, never anything that came from Spotify.

use crate::{local, youtube};

/// Where a song comes from that may be cast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    YouTube,
    /// The user's own file.
    Own,
}

/// `None` for everything that may not be cast. Only the address counts: a
/// download of a song from Spotify keeps the one it has there.
pub fn origin(uri: &str) -> Option<Origin> {
    if youtube::track_id(uri).is_some() {
        Some(Origin::YouTube)
    } else if local::is_local(uri) {
        Some(Origin::Own)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_from_spotify() {
        for uri in [
            "spotify:track:4uLU6hMCjMI75M1A2tKUQC",
            "spotify:episode:512ojhOuo1ktJprKbVcKyQ",
            "spotify:album:1",
            "spotify:yt",
            "demo:1:2",
            "",
        ] {
            assert_eq!(origin(uri), None, "{uri}");
        }
        assert_eq!(origin("spotify:local:A:B:C:9"), Some(Origin::Own));
        let song = "https://music.youtube.com/watch?v=dQw4w9WgXcQ";
        let song = youtube::address_in(song).unwrap();
        assert_eq!(origin(&song), Some(Origin::YouTube));
    }
}
