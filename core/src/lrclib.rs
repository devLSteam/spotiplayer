//! Lyrics from <https://lrclib.net>, a free collection, for songs without any
//! at Spotify. It learns the names of the song and nothing about the user.

use serde_json::Value;

use crate::lyrics::{time_words, Line, Sung};
use crate::{http, Error, Result};

const ADDRESS: &str = "https://lrclib.net/api/get";
const SEARCH: &str = "https://lrclib.net/api/search";
/// Another version of the song would have its words at other times.
const APART: f64 = 2.5;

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

/// Without what only says which version it is, as others write that another way.
fn bare(title: &str) -> &str {
    let mut end = title.len();
    for sign in [" - ", " (", " ["] {
        if let Some(at) = title.find(sign).filter(|at| *at > 0) {
            end = end.min(at);
        }
    }
    title[..end].trim()
}

/// A text of a YAML file, with quotes or without.
fn unquoted(text: &str) -> String {
    let text = text.trim();
    if text.len() >= 2 && text.starts_with('\'') && text.ends_with('\'') {
        return text[1..text.len() - 1].replace("''", "'");
    }
    if text.starts_with('"') {
        return serde_json::from_str(text).unwrap_or_default();
    }
    text.into()
}

/// Reads the times of the words. The file is YAML, but always written the same
/// way, so its lines are enough.
fn timed(file: &str) -> Vec<Sung> {
    struct Part {
        text: String,
        start: Option<u32>,
        end: Option<u32>,
        /// It begins a line.
        first: bool,
    }
    let mut parts: Vec<Part> = Vec::new();
    // Where the parts of each line begin, and when the line ends.
    let mut ends: Vec<(usize, Option<u32>)> = Vec::new();
    let mut inside = false;
    for row in file.lines() {
        let depth = row.len() - row.trim_start().len();
        let row = row.trim_start();
        let (new, row) = match row.strip_prefix("- ") {
            Some(row) => (true, row),
            None => (false, row),
        };
        let Some((key, value)) = row.split_once(':') else {
            continue;
        };
        if depth == 0 && !new {
            inside = key == "lines";
            continue;
        }
        if !inside {
            continue;
        }
        let time = || value.trim().parse().ok();
        match (key, new) {
            ("text", true) if depth == 0 => ends.push((parts.len(), None)),
            ("text", true) => parts.push(Part {
                text: unquoted(value),
                start: None,
                end: None,
                first: ends.last().is_some_and(|(first, _)| *first == parts.len()),
            }),
            ("end_ms", false) if depth == 2 && ends.last().is_some_and(|l| l.0 == parts.len()) => {
                if let Some((_, end)) = ends.last_mut() {
                    *end = time();
                }
            }
            ("start_ms", false) if depth > 2 => {
                if let Some(part) = parts.last_mut() {
                    part.start = time();
                }
            }
            ("end_ms", false) if depth > 2 => {
                if let Some(part) = parts.last_mut() {
                    part.end = time();
                }
            }
            _ => {}
        }
    }
    let mut words: Vec<Sung> = Vec::new();
    // Syllables have no space between them.
    let mut open = false;
    let mut line = 0;
    for (n, part) in parts.iter().enumerate() {
        while ends.get(line + 1).is_some_and(|(first, _)| *first <= n) {
            line += 1;
        }
        let Some(start) = part.start else { continue };
        let next = parts.get(n + 1).filter(|next| !next.first);
        let end = part.end.or_else(|| match next {
            Some(next) => next.start,
            None => ends.get(line)?.1,
        });
        let end = end.unwrap_or(start + 300).max(start);
        let spaced = part.text.starts_with(char::is_whitespace);
        match words.last_mut() {
            Some(word) if open && !part.first && !spaced => {
                word.text += part.text.trim();
                word.end_ms = end;
            }
            _ => words.push(Sung {
                text: part.text.trim().into(),
                start_ms: start,
                end_ms: end,
            }),
        }
        open = !part.text.ends_with(char::is_whitespace);
    }
    words.retain(|word| !word.text.is_empty());
    words
}

/// The words that fit best to these lines. Several people wrote them down.
fn choose(json: &str, duration_ms: u32, lines: &[Line]) -> Vec<Sung> {
    let Ok(Value::Array(found)) = serde_json::from_str(json) else {
        return Vec::new();
    };
    let length = f64::from(duration_ms) / 1000.0;
    let same = |song: &&Value| {
        let duration = song["duration"].as_f64();
        duration.is_some_and(|duration| (duration - length).abs() <= APART)
    };
    let texts = lines.iter().filter(|line| !line.text.is_empty()).count();
    let mut best = (0, Vec::new());
    for song in found.iter().filter(same) {
        let words = timed(song["lyricsfile"].as_str().unwrap_or_default());
        if words.is_empty() {
            continue;
        }
        let (_, real) = time_words(&mut lines.to_vec(), &words);
        // Just a few lines are more likely by chance.
        if real > best.0 && real * 4 >= texts {
            best = (real, words);
        }
    }
    best.1
}

/// When each word is sung, as far as somebody wrote it down. Blocking.
pub(crate) fn words(song: &Song, lines: &[Line]) -> Result<Vec<Sung>> {
    let artist = song.artist.split(", ").next().unwrap_or_default();
    if song.title.is_empty() || artist.is_empty() {
        return Ok(Vec::new());
    }
    let encode = urlencoding::encode;
    let address = format!(
        "{SEARCH}?track_name={}&artist_name={}",
        encode(bare(&song.title)),
        encode(artist)
    );
    match http::json(&address, &[], None)? {
        (200, answer) => Ok(choose(&answer, song.duration_ms, lines)),
        (404, _) => Ok(Vec::new()),
        (status, _) => Err(Error::Other(format!(
            "LRCLIB answered with status {status}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "version: '1.0'
metadata:
  title: 'lines: none'
lines:
- text: I've been, love
  start_ms: 1000
  end_ms: 2500
  words:
  - text: 'I''ve '
    start_ms: 1039
  - text: be
    start_ms: 1300
  - text: 'en, '
    start_ms: 1500
  - text: \"lo\\u0076e\"
    start_ms: 1800
- text: 'No: words'
  start_ms: 3000
  end_ms: 4000
- text: Ja
  start_ms: 5000
  end_ms: 6000
  words:
  - text: Ja
    start_ms: 5100
    end_ms: 5700
plain: x
";

    #[test]
    fn reads_the_times_of_words() {
        let words = timed(FILE);
        let words: Vec<_> = words
            .iter()
            .map(|word| (word.text.as_str(), word.start_ms, word.end_ms))
            .collect();
        let expected = [
            ("I've", 1039, 1300),
            ("been,", 1300, 1800),
            ("love", 1800, 2500),
            ("Ja", 5100, 5700),
        ];
        assert_eq!(words, expected);
        assert!(timed("nothing").is_empty());
    }

    #[test]
    fn takes_the_words_of_the_same_version() {
        let line = |start_ms, text: &str| Line {
            start_ms: Some(start_ms),
            text: text.into(),
        };
        let lines = [line(1000, "I've been, love"), line(5000, "Ja")];
        let found = |duration: f64| {
            serde_json::json!([
                { "duration": 60.0, "lyricsfile": null },
                { "duration": duration, "lyricsfile": FILE },
            ])
            .to_string()
        };
        assert_eq!(choose(&found(61.0), 60_000, &lines).len(), 4);
        assert!(choose(&found(70.0), 60_000, &lines).is_empty());
        assert!(choose("no json", 60_000, &lines).is_empty());
    }

    #[test]
    fn asks_without_the_version() {
        assert_eq!(bare("Song - Remastered 2011"), "Song");
        assert_eq!(bare("Song (feat. Nobody) [Live]"), "Song");
        assert_eq!(bare("(I Can) Song"), "(I Can) Song");
    }

    /// Asks the real one.
    #[test]
    #[ignore]
    fn finds_words() {
        let songs = [
            ("99 Luftballons", "Nena", 232_000),
            ("Blinding Lights", "The Weeknd", 200_000),
            ("Shape of You", "Ed Sheeran", 233_700),
            ("Bohemian Rhapsody - Remastered 2011", "Queen", 354_300),
            ("Someone Like You", "Adele", 285_000),
            ("Atemlos durch die Nacht", "Helene Fischer", 219_000),
        ];
        let mut some = 0;
        for (title, artist, duration_ms) in songs {
            let song = Song {
                title: title.into(),
                artist: artist.into(),
                album: String::new(),
                duration_ms,
            };
            let mut lines = find(&song).unwrap().unwrap_or_default();
            let texts = lines.iter().filter(|line| !line.text.is_empty()).count();
            let words = words(&song, &lines).unwrap();
            let (_, real) = time_words(&mut lines, &words);
            println!("{title}: {} words, {real} of {texts} lines", words.len());
            some += usize::from(real > 0);
        }
        assert!(some >= 3);
    }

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
