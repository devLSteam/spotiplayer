//! What friends do with each other beside notes: chats, a song of the day, and
//! comparing what they listen to. `supabase/` has the other end. Everybody goes
//! by their name at Spotify, as in [`crate::notes`]. All blocking.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cloud::{read, Cloud};
use crate::Result;

/// How many letters a message can have.
pub const LONGEST_MESSAGE: usize = 1000;
/// Messages that come at once.
pub const AT_ONCE: usize = 50;
/// Reactions to choose from.
pub const REACTIONS: [&str; 6] = ["🔥", "❤️", "😂", "😮", "😢", "👏"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum What {
    #[default]
    Text,
    Song,
    /// To what the other one hears.
    Reaction,
    /// Shows up when the song gets there.
    Moment,
    /// The link to a Jam.
    Jam,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Message {
    pub id: i64,
    pub mine: bool,
    pub kind: What,
    pub text: String,
    pub track: Option<String>,
    /// Where the song starts, or the place of a moment.
    pub at_ms: u32,
    /// Unix seconds.
    pub made_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Chat {
    pub id: String,
    pub with: String,
    pub accepted: bool,
    /// This user began it.
    pub asked: bool,
    /// The last message the other one has read.
    pub read: i64,
    pub unread: usize,
    pub last: Message,
}

/// Something to send.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Letter {
    pub kind: What,
    pub text: String,
    pub track: Option<String>,
    pub at_ms: u32,
}

/// What a friend said about a place in a song.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Moment {
    pub by: String,
    pub text: String,
    pub track: String,
    pub at_ms: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct DaySong {
    pub by: String,
    pub track: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct DaySongs {
    pub own: Option<String>,
    /// How many friends have shared one.
    pub count: usize,
    /// Which, once the user has, too.
    pub songs: Vec<DaySong>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Favourite {
    pub uri: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Taste {
    pub by: String,
    /// The Monday of the week of the minutes, like 2027-01-04.
    pub week: String,
    pub minutes: u32,
    /// The best first.
    pub artists: Vec<Favourite>,
}

/// How alike two are, from 0 to 100, and whom both like, the best first.
/// Favourites at the top count more.
pub fn compare<'a>(own: &'a [Favourite], other: &[Favourite]) -> (u32, Vec<&'a Favourite>) {
    let weight = |place: usize| 1.0 / (place as f32 + 3.0).sqrt();
    let mut common: Vec<(f32, &Favourite)> = Vec::new();
    for (i, artist) in own.iter().enumerate() {
        if let Some(j) = other.iter().position(|o| o.uri == artist.uri) {
            common.push((weight(i).min(weight(j)), artist));
        }
    }
    common.sort_by(|a, b| b.0.total_cmp(&a.0));
    let most: f32 = (0..own.len().min(other.len())).map(weight).sum();
    let alike: f32 = common.iter().map(|(weight, _)| weight).sum();
    // Few have even half of their favourites in common.
    let score = match most > 0.0 {
        true => (alike / most).sqrt() * 100.0,
        false => 0.0,
    };
    (
        score.round() as u32,
        common.into_iter().map(|(_, artist)| artist).collect(),
    )
}

impl Cloud {
    /// Lets in those whom the user follows.
    pub fn see_chats(&self, follows: &[String]) -> Result<Vec<Chat>> {
        read(self.social("see_chats", json!({"follows": follows}))?)
    }

    /// The last ones, or those before one. The oldest first.
    pub fn see_messages(&self, chat: &str, before: Option<i64>) -> Result<Vec<Message>> {
        read(self.social("see_messages", json!({"chat": chat, "before": before}))?)
    }

    pub fn see_moments(&self) -> Result<Vec<Moment>> {
        read(self.social("see_moments", json!({}))?)
    }

    /// Returns the number of the message.
    pub fn send_message(&self, to: &str, letter: &Letter) -> Result<i64> {
        let mut body = json!(letter);
        body["recipient"] = to.into();
        read(self.social("send_message", body)?)
    }

    pub fn read_chat(&self, chat: &str, upto: i64) -> Result<()> {
        self.social("read_chat", json!({"chat": chat, "upto": upto}))
            .map(drop)
    }

    pub fn accept_chat(&self, chat: &str) -> Result<()> {
        self.social("accept_chat", json!({"chat": chat})).map(drop)
    }

    /// For both.
    pub fn delete_chat(&self, chat: &str) -> Result<()> {
        self.social("delete_chat", json!({"chat": chat})).map(drop)
    }

    pub fn delete_message(&self, message: i64) -> Result<()> {
        self.social("delete_message", json!({"message": message}))
            .map(drop)
    }

    pub fn set_blocked(&self, name: &str, blocked: bool) -> Result<()> {
        self.social("set_blocked", json!({"name": name, "blocked": blocked}))
            .map(drop)
    }

    pub fn see_blocked(&self) -> Result<Vec<String>> {
        read(self.social("see_blocked", json!({}))?)
    }

    /// Sends the last messages of the other one to the developers, and blocks
    /// them.
    pub fn report_chat(&self, chat: &str) -> Result<()> {
        self.social("report_chat", json!({"chat": chat})).map(drop)
    }

    pub fn share_day_song(&self, track: &str, friends: &[String]) -> Result<()> {
        self.social(
            "share_day_song",
            json!({"track": track, "audience": friends}),
        )
        .map(drop)
    }

    pub fn see_day_songs(&self, follows: &[String]) -> Result<DaySongs> {
        read(self.social("see_day_songs", json!({"follows": follows}))?)
    }

    pub fn share_taste(&self, own: &Taste, friends: &[String]) -> Result<()> {
        let body = json!({
            "week": own.week, "minutes": own.minutes, "artists": own.artists,
            "audience": friends,
        });
        self.social("share_taste", body).map(drop)
    }

    pub fn hide_taste(&self) -> Result<()> {
        self.social("hide_taste", json!({})).map(drop)
    }

    /// Only of friends who share theirs, and nothing if the user does not.
    pub fn see_tastes(&self, follows: &[String]) -> Result<Vec<Taste>> {
        read(self.social("see_tastes", json!({"follows": follows}))?)
    }

    fn social(&self, function: &str, body: Value) -> Result<Value> {
        self.call(&format!("/rest/v1/rpc/{function}"), Some(&body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::tests::{server, session};

    fn likes(names: &[&str]) -> Vec<Favourite> {
        let like = |name: &&str| Favourite {
            uri: format!("spotify:artist:{name}"),
            name: name.to_string(),
        };
        names.iter().map(like).collect()
    }

    #[test]
    fn compares_tastes() {
        let own = likes(&["a", "b", "c", "d"]);
        assert_eq!(compare(&own, &own).0, 100);
        assert_eq!(compare(&own, &likes(&["x", "y"])), (0, vec![]));
        assert_eq!(compare(&own, &[]).0, 0);
        let (score, common) = compare(&own, &likes(&["x", "c", "a", "y"]));
        assert!((30..90).contains(&score), "{score}");
        let common: Vec<&str> = common.iter().map(|artist| artist.name.as_str()).collect();
        assert_eq!(common, ["a", "c"]);
        // The other way round it is the same.
        assert_eq!(compare(&likes(&["x", "c", "a", "y"]), &own).0, score);
    }

    #[test]
    fn writes_and_reads() {
        let dir = tempfile::tempdir().unwrap();
        let (address, asked) = server(vec![
            (200, session("one", "r1")),
            (200, json!(7)),
            (
                200,
                json!([{"id": "c", "with": "ida", "accepted": false, "asked": true, "read": 0,
                    "unread": 0, "last": {"id": 7, "mine": true, "kind": "moment",
                        "text": "here", "track": "spotify:track:x", "at_ms": 83000,
                        "made_at": 5}}]),
            ),
        ]);
        let cloud = Cloud::at(dir.path().join("x"), &address);
        cloud.enter_password("a@example.invalid", "x").unwrap();
        let letter = Letter {
            kind: What::Moment,
            text: "here".into(),
            track: Some("spotify:track:x".into()),
            at_ms: 83_000,
        };
        assert_eq!(cloud.send_message("ida", &letter).unwrap(), 7);
        let chats = cloud.see_chats(&[]).unwrap();
        assert_eq!(chats[0].last.kind, What::Moment);
        let asked: Vec<_> = asked.iter().collect();
        assert_eq!(asked[1].1["recipient"], "ida");
        assert_eq!(asked[1].1["kind"], "moment");
    }
}
