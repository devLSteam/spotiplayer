//! Notes: a line and a song that friends see for a day. They are kept by the
//! account of spotiplayer, but friends know each other by their names at
//! Spotify; `supabase/functions/link-spotify` finds out who has which. All
//! blocking.

use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::auth::{ask_browser, Prompt, Proof};
use crate::browse::Kind;
use crate::cloud::{read, Cloud};
use crate::{youtube, Error, Result};

/// How many letters a note can have.
pub const LONGEST: usize = 60;
/// How much of a song is heard with a note, in milliseconds. As long as
/// elsewhere.
pub const CLIP_MS: u32 = 30_000;
/// And an answer to one.
pub const LONGEST_ANSWER: usize = 100;
/// How many friends can be mentioned.
pub const MOST_TAGS: usize = 10;
/// The server takes no more.
const MOST_FRIENDS: usize = 5000;

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Note {
    pub id: String,
    /// The name of the account at Spotify, as all others here.
    pub by: String,
    pub text: String,
    pub track: Option<String>,
    /// Where the song starts.
    pub start_ms: u32,
    pub tags: Vec<String>,
    /// Unix seconds.
    pub made_at: i64,
    pub until: i64,
    /// What this user answered.
    pub heart: bool,
    pub answer: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Answer {
    pub by: String,
    pub heart: bool,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Notes {
    /// Whose account at Spotify was connected.
    pub me: Option<String>,
    /// With the own one, the latest first.
    pub notes: Vec<Note>,
    /// To the own note.
    pub answers: Vec<Answer>,
}

/// Something to share.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub text: String,
    pub track: Option<String>,
    pub start_ms: u32,
    pub tags: Vec<String>,
}

/// Whether friends can hear it, too. They have no local files.
pub fn can_share(uri: &str) -> bool {
    let id = uri.strip_prefix("spotify:track:").unwrap_or_default();
    Kind::of(uri) == Some(Kind::Track)
        && !youtube::is(uri)
        && id.len() == 22
        && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn some(friends: &[String]) -> &[String] {
    &friends[..friends.len().min(MOST_FRIENDS)]
}

impl Cloud {
    /// Proves who the user is at Spotify, and returns the name there. It asks
    /// for no permissions, so the server could not do anything with it.
    pub fn link_spotify(&self, cancel: &CancellationToken, open: &dyn Fn(&str)) -> Result<String> {
        let show = |prompt: Prompt| {
            if let Prompt::OpenUrl(url) = prompt {
                open(url);
            }
        };
        let Proof { code, verifier } = ask_browser("", cancel, &show)?;
        let body = json!({"code": code, "verifier": verifier});
        let answer = self.call("/functions/v1/link-spotify", Some(&body))?;
        let name = answer["spotify"].as_str().map(str::to_string);
        name.ok_or_else(|| Error::Other("unreadable answer of the server".into()))
    }

    /// Removes the note, too.
    pub fn unlink_spotify(&self) -> Result<()> {
        self.note("unlink_spotify", &json!({})).map(drop)
    }

    /// The own note and those of friends who follow back.
    pub fn see_notes(&self, follows: &[String]) -> Result<Notes> {
        read(self.note("see_notes", &json!({"follows": some(follows)}))?)
    }

    /// Replaces the last one. Only these friends can see it.
    pub fn post_note(&self, draft: &Draft, friends: &[String]) -> Result<()> {
        let body = json!({
            "text": draft.text, "track": draft.track, "start_ms": draft.start_ms,
            "tags": draft.tags, "audience": some(friends),
        });
        self.note("post_note", &body).map(drop)
    }

    pub fn remove_note(&self) -> Result<()> {
        self.note("remove_note", &json!({})).map(drop)
    }

    pub fn answer_note(&self, note: &str, heart: bool, text: &str) -> Result<()> {
        let body = json!({"note": note, "heart": heart, "text": text});
        self.note("answer_note", &body).map(drop)
    }

    fn note(&self, function: &str, body: &Value) -> Result<Value> {
        self.call(&format!("/rest/v1/rpc/{function}"), Some(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::tests::{server, session};

    #[test]
    fn knows_what_friends_can_hear() {
        assert!(can_share("spotify:track:4uLU6hMCjMI75M1A2tKUQC"));
        for no in [
            "",
            "spotify:album:4uLU6hMCjMI75M1A2tKUQC",
            "spotify:track:x",
        ] {
            assert!(!can_share(no), "{no}");
        }
    }

    #[test]
    fn shares_and_sees_notes() {
        let dir = tempfile::tempdir().unwrap();
        let (address, asked) = server(vec![
            (200, session("one", "r1")),
            (204, Value::Null),
            (
                200,
                json!({"me": "ada", "answers": [{"by": "ida", "heart": true, "text": ""}],
                    "notes": [{"id": "n1", "by": "ida", "text": "hi", "track": null,
                        "start_ms": 0, "tags": ["ada"], "made_at": 5, "until": 9,
                        "heart": false, "answer": ""}]}),
            ),
            (400, json!({"message": "this note is gone"})),
        ]);
        let cloud = Cloud::at(dir.path().join("x"), &address);
        cloud.enter_password("a@example.invalid", "x").unwrap();
        let friends = ["ida".to_string()];
        let draft = Draft {
            text: "Up late".into(),
            start_ms: 42_000,
            ..Default::default()
        };
        cloud.post_note(&draft, &friends).unwrap();
        let seen = cloud.see_notes(&friends).unwrap();
        assert_eq!(seen.me.as_deref(), Some("ada"));
        assert_eq!((seen.notes[0].tags.len(), seen.answers.len()), (1, 1));
        let gone = cloud.answer_note("n1", true, "").unwrap_err();
        assert!(gone.to_string().contains("gone"));

        let asked: Vec<_> = asked.iter().collect();
        assert!(asked[1].0.starts_with("POST /rest/v1/rpc/post_note "));
        assert_eq!(asked[1].1["audience"], json!(["ida"]));
        assert_eq!(asked[1].1["start_ms"], 42_000);
        assert_eq!(asked[2].1["follows"], json!(["ida"]));
    }
}
