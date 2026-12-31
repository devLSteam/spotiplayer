//! Scrobbling to ListenBrainz: when a song counts, what is sent and the queue
//! of what could not be sent yet.
//! <https://listenbrainz.readthedocs.io/en/latest/users/api/core.html>

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{http, Result};

const API: &str = "https://api.listenbrainz.org/1";
const APP: &str = "spotiplayer";
/// A song counts after half of it, or after this much.
const ENOUGH_MS: u64 = 4 * 60 * 1000;
/// The oldest are given up beyond this.
const LONGEST: usize = 2000;
/// Listens in one request. The server takes up to 1000.
const BATCH: usize = 50;
/// The server asks for no more than one request a second.
pub const PACE: Duration = Duration::from_secs(1);
const FIRST_WAIT: Duration = Duration::from_secs(60);
const LONGEST_WAIT: Duration = Duration::from_secs(60 * 60);

/// One song that was heard.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Listen {
    /// When it started, in seconds since 1970.
    pub listened_at: i64,
    pub artist: String,
    pub title: String,
    pub album: String,
    pub duration_ms: u32,
    /// Only tells where it came from. Paths of files are never sent.
    pub uri: String,
}

impl Listen {
    fn json(&self, when: bool) -> Value {
        let mut info = json!({
            "media_player": APP,
            "submission_client": APP,
            "submission_client_version": env!("CARGO_PKG_VERSION"),
        });
        if self.duration_ms > 0 {
            info["duration_ms"] = self.duration_ms.into();
        }
        if let Some(id) = self.uri.strip_prefix("spotify:track:") {
            let address = format!("https://open.spotify.com/track/{id}");
            info["music_service"] = "spotify.com".into();
            info["spotify_id"] = address.clone().into();
            info["origin_url"] = address.into();
        } else if let Some(id) = self.uri.strip_prefix("spotify:yt-track:") {
            info["music_service"] = "youtube.com".into();
            info["origin_url"] = format!("https://music.youtube.com/watch?v={id}").into();
        }
        let mut track = json!({
            "artist_name": self.artist,
            "track_name": self.title,
            "additional_info": info,
        });
        if !self.album.is_empty() {
            track["release_name"] = self.album.as_str().into();
        }
        let mut listen = json!({ "track_metadata": track });
        if when {
            listen["listened_at"] = self.listened_at.into();
        }
        listen
    }
}

fn payload(listens: &[Listen]) -> Value {
    let kind = if listens.len() == 1 {
        "single"
    } else {
        "import"
    };
    let listens: Vec<Value> = listens.iter().map(|listen| listen.json(true)).collect();
    json!({ "listen_type": kind, "payload": listens })
}

fn playing_now(listen: &Listen) -> Value {
    json!({ "listen_type": "playing_now", "payload": [listen.json(false)] })
}

/// Counts how much of the song that plays was really heard.
#[derive(Debug, Default)]
pub struct Counter {
    uri: String,
    started: i64,
    heard_ms: u64,
    counted: bool,
    told: bool,
}

impl Counter {
    fn follow(&mut self, uri: &str, now: i64) {
        if self.uri != uri {
            *self = Self {
                uri: uri.into(),
                started: now,
                ..Self::default()
            };
        }
    }

    /// True once for each time it plays, to say that it plays now.
    pub fn begins(&mut self, uri: &str, now: i64) -> bool {
        self.follow(uri, now);
        !std::mem::replace(&mut self.told, true)
    }

    /// `ms` more of it were heard. Gives the start of the play once, when it
    /// counts.
    pub fn heard(&mut self, uri: &str, duration_ms: u32, ms: u64, now: i64) -> Option<i64> {
        self.follow(uri, now - (ms / 1000) as i64);
        let duration = u64::from(duration_ms);
        let enough = match duration {
            0 => ENOUGH_MS,
            duration => (duration / 2).min(ENOUGH_MS),
        };
        self.heard_ms += ms;
        let counts = !self.counted && self.heard_ms >= enough;
        self.counted |= counts;
        let started = counts.then_some(self.started);
        // It started over, as with repeating one song.
        if duration > 0 && self.counted && self.heard_ms >= duration {
            self.heard_ms -= duration;
            self.started = now - (self.heard_ms / 1000) as i64;
            self.counted = false;
            self.told = false;
        }
        started
    }

    /// Something else plays now.
    pub fn over(&mut self) {
        *self = Self::default();
    }
}

/// What the server made of a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Taken. How long to wait before the next one.
    Sent(Duration),
    /// Something in it is wrong.
    Rejected,
    /// The token is not valid.
    Denied,
    /// Too many requests.
    Limited(Duration),
    /// No network, or the server has trouble.
    Failed,
}

fn outcome(status: u16, remaining: Option<u64>, reset_in: Option<u64>) -> Outcome {
    let reset = Duration::from_secs(reset_in.unwrap_or(10)).max(PACE);
    match status {
        200..=299 if remaining == Some(0) => Outcome::Sent(reset),
        200..=299 => Outcome::Sent(PACE),
        400 | 413 => Outcome::Rejected,
        401 => Outcome::Denied,
        429 => Outcome::Limited(reset),
        _ => Outcome::Failed,
    }
}

/// Listens that wait to be sent, the oldest first.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Queue {
    pub listens: Vec<Listen>,
    /// So many at the front go one by one, to find the one that is wrong.
    alone: usize,
    #[serde(skip)]
    failed: u32,
}

impl Queue {
    pub fn add(&mut self, listen: Listen) {
        self.listens.push(listen);
        let over = self.listens.len().saturating_sub(LONGEST);
        self.listens.drain(..over);
        self.alone = self.alone.saturating_sub(over);
    }

    pub fn batch(&self) -> &[Listen] {
        let most = if self.alone > 0 { 1 } else { BATCH };
        &self.listens[..self.listens.len().min(most)]
    }

    /// Takes in what happened to the first `sent` listens. Gives how long to
    /// wait before the next request.
    pub fn done(&mut self, sent: usize, outcome: Outcome) -> Duration {
        let sent = sent.min(self.listens.len());
        if !matches!(outcome, Outcome::Failed) {
            self.failed = 0;
        }
        match outcome {
            Outcome::Sent(wait) => {
                self.listens.drain(..sent);
                self.alone = self.alone.saturating_sub(sent);
                wait
            }
            Outcome::Rejected => {
                if sent == 1 {
                    self.listens.remove(0);
                    self.alone = self.alone.saturating_sub(1);
                } else {
                    self.alone = sent;
                }
                PACE
            }
            Outcome::Limited(wait) => wait,
            Outcome::Denied => Duration::ZERO,
            Outcome::Failed => {
                let wait = FIRST_WAIT * 2u32.pow(self.failed.min(6));
                self.failed += 1;
                wait.min(LONGEST_WAIT)
            }
        }
    }
}

fn request(token: &str, path: &str, body: Option<&Value>) -> Result<http::Limited> {
    let token = format!("Token {token}");
    http::json_limited(&format!("{API}/{path}"), &[("Authorization", &token)], body)
}

fn send(token: &str, body: &Value) -> Outcome {
    match request(token, "submit-listens", Some(body)) {
        Ok(answer) => outcome(answer.status, answer.remaining, answer.reset_in),
        Err(e) => {
            log::debug!("cannot reach ListenBrainz: {e}");
            Outcome::Failed
        }
    }
}

pub fn submit(token: &str, listens: &[Listen]) -> Outcome {
    send(token, &payload(listens))
}

pub fn submit_playing_now(token: &str, listen: &Listen) -> Outcome {
    send(token, &playing_now(listen))
}

fn user_name(status: u16, body: &str) -> Option<Option<String>> {
    if status == 401 {
        return Some(None);
    }
    let body: Value = serde_json::from_str(body).ok()?;
    match body["valid"].as_bool()? {
        true => Some(Some(body["user_name"].as_str()?.into())),
        false => Some(None),
    }
}

/// The name of the user of this token, or `None` if it is not valid. An error
/// if the server could not tell.
pub fn validate(token: &str) -> Result<Option<String>> {
    let answer = request(token, "validate-token", None)?;
    user_name(answer.status, &answer.body).ok_or_else(|| {
        std::io::Error::other(format!("ListenBrainz answered {}", answer.status)).into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listen(at: i64) -> Listen {
        Listen {
            listened_at: at,
            artist: "Artist".into(),
            title: "Title".into(),
            duration_ms: 200_000,
            uri: "spotify:track:abc".into(),
            ..Listen::default()
        }
    }

    #[test]
    fn counts_after_half() {
        let mut counter = Counter::default();
        assert!(counter.begins("a", 1000));
        assert!(!counter.begins("a", 1001));
        assert_eq!(counter.heard("a", 200_000, 99_999, 1100), None);
        assert_eq!(counter.heard("a", 200_000, 1, 1100), Some(1000));
        assert_eq!(counter.heard("a", 200_000, 50_000, 1150), None);
        // Repeated.
        assert_eq!(counter.heard("a", 200_000, 50_000, 1200), None);
        assert!(counter.begins("a", 1200));
        assert_eq!(counter.heard("a", 200_000, 100_000, 1300), Some(1200));
    }

    #[test]
    fn counts_after_four_minutes() {
        let mut counter = Counter::default();
        assert_eq!(counter.heard("long", 3_600_000, 239_000, 1239), None);
        assert_eq!(counter.heard("long", 3_600_000, 1000, 1240), Some(1000));
        counter.over();
        assert_eq!(counter.heard("unknown", 0, 239_999, 0), None);
        assert!(counter.heard("unknown", 0, 1, 0).is_some());
    }

    #[test]
    fn payloads() {
        let one = payload(&[listen(5)]);
        assert_eq!(one["listen_type"], "single");
        let first = &one["payload"][0];
        assert_eq!(first["listened_at"], 5);
        assert_eq!(first["track_metadata"]["track_name"], "Title");
        assert!(first["track_metadata"].get("release_name").is_none());
        let info = &first["track_metadata"]["additional_info"];
        assert_eq!(info["music_service"], "spotify.com");
        assert_eq!(info["duration_ms"], 200_000);
        assert_eq!(payload(&[listen(1), listen(2)])["listen_type"], "import");
        let now = playing_now(&listen(5));
        assert_eq!(now["listen_type"], "playing_now");
        assert!(now["payload"][0].get("listened_at").is_none());
        let local = Listen {
            uri: "spotify:local:A:B:C:1".into(),
            ..listen(1)
        };
        assert!(!local.json(true).to_string().contains("local"));
    }

    #[test]
    fn queue_sends_once_and_drops_what_is_wrong() {
        let mut queue = Queue::default();
        for at in 0..LONGEST as i64 + 1 {
            queue.add(listen(at));
        }
        assert_eq!(
            (queue.listens.len(), queue.listens[0].listened_at),
            (LONGEST, 1)
        );
        queue.listens.truncate(3);
        assert_eq!(queue.done(3, Outcome::Failed), FIRST_WAIT);
        assert_eq!(queue.done(3, Outcome::Failed), FIRST_WAIT * 2);
        queue.done(3, Outcome::Limited(PACE));
        queue.done(3, Outcome::Denied);
        assert_eq!(queue.batch().len(), 3);
        queue.done(3, Outcome::Rejected);
        assert_eq!(queue.batch().len(), 1);
        queue.done(1, Outcome::Sent(PACE));
        queue.done(1, Outcome::Rejected);
        assert_eq!(queue.batch(), [listen(3)]);
        let kept = serde_json::to_string(&queue).unwrap();
        let mut queue: Queue = serde_json::from_str(&kept).unwrap();
        queue.done(1, Outcome::Sent(PACE));
        assert!(queue.batch().is_empty());
    }

    #[test]
    fn reads_answers() {
        assert_eq!(outcome(200, Some(0), Some(7)), Outcome::Sent(PACE * 7));
        assert_eq!(outcome(429, None, Some(3)), Outcome::Limited(PACE * 3));
        assert_eq!(outcome(401, None, None), Outcome::Denied);
        assert_eq!(outcome(503, None, None), Outcome::Failed);
        let valid = r#"{"valid":true,"user_name":"u"}"#;
        assert_eq!(user_name(200, valid), Some(Some("u".into())));
        assert_eq!(user_name(200, r#"{"valid":false}"#), Some(None));
        assert_eq!(user_name(500, "no"), None);
    }
}
