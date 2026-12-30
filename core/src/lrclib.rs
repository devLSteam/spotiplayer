//! Lyrics from <https://lrclib.net>, a free collection, for songs without any
//! at Spotify. It learns the names of the song and nothing about the user.

use serde_json::Value;

use crate::lyrics::Line;
use crate::{http, Error, Result};

const ADDRESS: &str = "https://lrclib.net/api/get";

/// What tells one song from another there.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Song {
    pub title: String,
    /// All of them, with commas in between.
    pub artist: String,
    pub album: String,
    pub duration_ms: u32,
}

fn address(song: &Song, artist: &str) -> String {
    let encode = urlencoding::encode;
    let mut address = format!(
        "{ADDRESS}?track_name={}&artist_name={}&duration={}",
        encode(&song.title),
        encode(artist),
        (song.duration_ms + 500) / 1000
    );
    if !song.album.is_empty() {
        address += &format!("&album_name={}", encode(&song.album));
    }
    address
}

/// The place in a song, such as "01:23.45".
fn time(text: &str) -> Option<u32> {
    let (minutes, seconds) = text.trim().split_once(':')?;
    let minutes: u32 = minutes.parse().ok()?;
    let seconds: f64 = seconds.parse().ok()?;
    let ms = (0.0..60.0)
        .contains(&seconds)
        .then_some((seconds * 1000.0).round() as u32)?;
    minutes.checked_mul(60_000)?.checked_add(ms)
}

/// Reads the LRC format. A line may be sung at several times.
fn synced(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    for line in text.lines() {
        let (mut rest, mut starts) = (line.trim(), Vec::new());
        while let Some((start, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            // Others tell the artist and the like, or are sung.
            let Some(start) = time(start) else { break };
            starts.push(start);
            rest = after.trim_start();
        }
        lines.extend(starts.into_iter().map(|start| Line {
            start_ms: Some(start),
            text: rest.trim().into(),
        }));
    }
    lines.sort_by_key(|line| line.start_ms);
    lines
}

/// `None` without any words, as for instrumental songs.
fn read(json: &str) -> Option<Vec<Line>> {
    let answer: Value = serde_json::from_str(json).ok()?;
    let sung = |lines: &Vec<Line>| lines.iter().any(|line| !line.text.is_empty());
    let timed = answer["syncedLyrics"].as_str().map(synced).filter(sung);
    timed.or_else(|| {
        let plain = answer["plainLyrics"].as_str()?.lines().map(|line| Line {
            start_ms: None,
            text: line.trim().into(),
        });
        Some(plain.collect()).filter(sung)
    })
}

/// `None` if the song is not known there. Blocking.
pub(crate) fn find(song: &Song) -> Result<Option<Vec<Line>>> {
    if song.title.is_empty() || song.artist.is_empty() {
        return Ok(None);
    }
    // Some are only known by the first one.
    let first = song.artist.split(", ").next().unwrap_or_default();
    let mut artists = vec![song.artist.as_str()];
    if first != song.artist {
        artists.push(first);
    }
    for artist in artists {
        match http::json(&address(song, artist), &[], None)? {
            (200, answer) => return Ok(read(&answer)),
            (404, _) => {}
            (status, _) => {
                return Err(Error::Other(format!(
                    "LRCLIB answered with status {status}"
                )))
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_kinds() {
        let line = |start_ms, text: &str| Line {
            start_ms,
            text: text.into(),
        };
        let both = r#"{"plainLyrics":"One\n\nTwo","syncedLyrics":
            "[ar:Nobody]\n[00:01.50] One\n[01:02.03][00:09] Again\n[00:05.00]\n[Choir] x"}"#;
        assert_eq!(
            read(both).unwrap(),
            [
                line(Some(1500), "One"),
                line(Some(5000), ""),
                line(Some(9000), "Again"),
                line(Some(62_030), "Again"),
            ]
        );
        let plain = r#"{"plainLyrics":"One\n\nTwo","syncedLyrics":null}"#;
        let lines = [line(None, "One"), line(None, ""), line(None, "Two")];
        assert_eq!(read(plain).unwrap(), lines);
        let none = r#"{"instrumental":true,"plainLyrics":null,"syncedLyrics":null}"#;
        assert_eq!(read(none), None);
        assert_eq!(read("no json"), None);
    }

    #[test]
    fn asks_with_the_names() {
        let song = Song {
            title: "A & B".into(),
            artist: "C, D".into(),
            album: String::new(),
            duration_ms: 61_700,
        };
        let asked = address(&song, "C");
        assert!(asked.ends_with("?track_name=A%20%26%20B&artist_name=C&duration=62"));
    }

    /// Asks the real one.
    #[test]
    #[ignore]
    fn finds_a_song() {
        let song = Song {
            title: "Bohemian Rhapsody".into(),
            artist: "Queen, Nobody".into(),
            album: "A Night at the Opera".into(),
            duration_ms: 354_300,
        };
        let lines = find(&song).unwrap().unwrap();
        assert!(lines.len() > 20 && lines[0].start_ms.is_some());
        let unknown = Song {
            title: "No such song 0815".into(),
            ..song
        };
        assert_eq!(find(&unknown).unwrap(), None);
    }
}
