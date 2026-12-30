//! Files of the user that are in playlists. Spotify only keeps what their tags
//! say: `spotify:local:<artist>:<album>:<title>:<seconds>`.

use std::collections::HashMap;
use std::io::{Read, Seek};

use librespot_core::SpotifyUri;
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::Accessor;

use crate::{Details, Known, Offer};

/// How far the length may be from the one in the playlist.
const TOLERANCE: u64 = 2;

/// What the player can read.
pub const EXTENSIONS: [&str; 7] = ["mp3", "flac", "ogg", "wav", "m4a", "m4p", "mp4"];

pub fn is_local(uri: &str) -> bool {
    uri.starts_with("spotify:local:")
}

/// What a file or an entry of a playlist says about itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct About {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub seconds: u64,
}

/// Undoes the encoding of a part of an address, where a plus is a space.
fn plain(part: &str) -> String {
    let part = part.replace('+', " ");
    let text = urlencoding::decode_binary(part.as_bytes());
    trimmed(&String::from_utf8_lossy(&text)).to_string()
}

/// Some tags are padded.
fn trimmed(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\0')
}

/// What the address of a local file says; `None` for any other.
pub fn about(uri: &str) -> Option<About> {
    match SpotifyUri::from_uri(uri).ok()? {
        SpotifyUri::Local {
            artist,
            album_title,
            track_title,
            duration,
        } => Some(About {
            title: plain(&track_title),
            artist: plain(&artist),
            album: plain(&album_title),
            seconds: duration.as_secs(),
        }),
        _ => None,
    }
}

/// All there is to know about a local file without having it.
pub fn details(uri: &SpotifyUri) -> Option<Details> {
    let about = about(&uri.to_uri())?;
    let duration_ms = u32::try_from(about.seconds).ok()?.checked_mul(1000)?;
    Some(Details {
        known: Known {
            title: about.title,
            artist: about.artist,
            album: about.album,
            ..Default::default()
        },
        duration_ms,
        cover_url: None,
        offer: Offer {
            formats: Vec::new(),
            duration_ms,
        },
        album: None,
        artists: Vec::new(),
        about: String::new(),
        date: 0,
    })
}

/// Reads the tags of a file. Without a title, its name is the title, as at
/// Spotify. `None` if it is no music.
pub fn read(file: impl Read + Seek, name: &str) -> Option<About> {
    let options = ParseOptions::new().read_cover_art(false);
    let probe = Probe::new(std::io::BufReader::new(file)).options(options);
    let file = probe.guess_file_type().ok()?.read().ok()?;
    let tag = file.primary_tag().or_else(|| file.first_tag());
    let text = |text: Option<std::borrow::Cow<str>>| {
        text.map_or_else(String::new, |text| trimmed(&text).to_string())
    };
    let title = text(tag.and_then(|tag| tag.title()));
    Some(About {
        title: match title.is_empty() {
            true => name.rsplit_once('.').map_or(name, |(name, _)| name).into(),
            false => title,
        },
        artist: text(tag.and_then(|tag| tag.artist())),
        album: text(tag.and_then(|tag| tag.album())),
        seconds: file.properties().duration().as_secs(),
    })
}

/// The files of a folder by what they say. `T` is where one is.
#[derive(Clone, Debug)]
pub struct Files<T>(HashMap<(String, String), Vec<(About, T)>>);

impl<T> Default for Files<T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

fn key(about: &About) -> (String, String) {
    (about.title.to_lowercase(), about.artist.to_lowercase())
}

impl<T> Files<T> {
    pub fn insert(&mut self, about: About, place: T) {
        self.0.entry(key(&about)).or_default().push((about, place));
    }

    /// The file that an address of a playlist means: the one from the same
    /// album if there are several, and then the one that is as long.
    pub fn get(&self, uri: &str) -> Option<&T> {
        let wanted = about(uri)?;
        let album = wanted.album.to_lowercase();
        let near = |about: &About| about.seconds.abs_diff(wanted.seconds);
        self.0
            .get(&key(&wanted))?
            .iter()
            .filter(|(about, _)| near(about) <= TOLERANCE)
            .min_by_key(|(about, _)| (about.album.to_lowercase() != album, near(about)))
            .map(|(_, place)| place)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(album: &str, seconds: u64) -> About {
        About {
            title: "Snomads Island".into(),
            artist: "David Wise".into(),
            album: album.into(),
            seconds,
        }
    }

    #[test]
    fn reads_addresses() {
        let uri = "spotify:local:David+Wise:Country%3A+Fr%C3%A9eze:Snomads+Island:127";
        assert_eq!(about(uri), Some(song("Country: Fréeze", 127)));
        let bare = about("spotify:local:::a%2Bb:5").unwrap();
        assert_eq!((bare.title.as_str(), bare.artist.as_str()), ("a+b", ""));
        assert_eq!(about("spotify:track:4cOdK2wGLETKBW3PvgPWqT"), None);
        assert!(is_local(uri) && !is_local("spotify:track:1"));
    }

    #[test]
    fn finds_the_right_file() {
        let mut files = Files::default();
        files.insert(song("First", 127), 1);
        files.insert(song("Second", 128), 2);
        files.insert(song("Second", 300), 3);
        let find = |album: &str, seconds: u64| {
            let uri = format!("spotify:local:david+wise:{album}:Snomads+Island:{seconds}");
            files.get(&uri).copied()
        };
        assert_eq!(find("First", 127), Some(1));
        assert_eq!(find("second", 127), Some(2));
        assert_eq!(find("Second", 299), Some(3));
        assert_eq!(find("Other", 128), Some(2));
        assert_eq!(find("First", 200), None);
        assert_eq!(files.get("spotify:local:::Snomads+Island:127"), None);
    }
}
