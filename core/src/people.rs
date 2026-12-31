//! Other people: their profiles, following them, what friends listen to, and
//! lists that mix the taste of several (Blend).

use std::collections::HashMap;

use futures_util::{stream, StreamExt};
use http::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::browse::{Entry, Kind};
use crate::client::Client;
use crate::error::{Error, Result};
use crate::uri::expand_short_link;
use crate::web::{field, flag, id_in, is_token, list, number, picture, text};

const PROFILES: &str = "/user-profile-view/v3/profile";
const BLEND: &str = "/blend-invitation";
/// Friends to show.
const FRIENDS: u32 = 30;
/// Profiles to ask for at the same time.
const AT_ONCE: usize = 4;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub uri: String,
    pub name: String,
    pub cover_url: Option<String>,
    pub followers: u64,
    pub following: u64,
    /// Whether this account follows them.
    pub followed: bool,
    pub artists: Vec<Entry>,
    pub playlists: Vec<Entry>,
}

/// What others see of an account.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Person {
    pub name: String,
    pub cover_url: Option<String>,
}

/// What somebody is listening to, or was.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    pub uri: String,
    pub name: String,
    pub cover_url: Option<String>,
    pub track: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub track_cover: Option<String>,
    /// Where they play it from.
    pub context: String,
    pub context_name: String,
    /// In seconds since 1970.
    pub time: i64,
    pub playing: bool,
}

/// An invitation to a Blend.
#[derive(Clone, Debug, PartialEq)]
pub enum Blend {
    /// It can be joined.
    Open { id: String, title: String },
    /// The list is there already.
    Ready(String),
}

/// The account name in the address of a user, which may be encoded or not.
pub fn user_name(uri: &str) -> String {
    let name = uri.strip_prefix("spotify:user:").unwrap_or_default();
    urlencoding::decode(name).unwrap_or_default().into_owned()
}

/// The same, ready for a path.
fn user(uri: &str) -> Result<String> {
    let name = user_name(uri);
    if name.is_empty() || name.contains([':', '/']) {
        return Err(Error::Unsupported(format!("This is not a profile: {uri}")));
    }
    Ok(urlencoding::encode(&name).into_owned())
}

fn entry(value: &Value, kind: Kind, subtitle: String) -> Option<Entry> {
    let (uri, title) = (text(value, "uri"), text(value, "name"));
    (Kind::of(&uri) == Some(kind) && !title.is_empty()).then(|| Entry {
        uri,
        kind,
        title,
        subtitle,
        cover_url: picture(&text(value, "image_url")),
        added_at: 0,
    })
}

fn playlists(value: &Value) -> Vec<Entry> {
    let playlists = list(value, "public_playlists").iter();
    let read = |list: &Value| entry(list, Kind::Playlist, text(list, "owner_name"));
    playlists.filter_map(read).collect()
}

fn read_profile(value: &Value, uri: &str) -> Profile {
    let artists = list(value, "recently_played_artists").iter();
    Profile {
        uri: uri.to_string(),
        name: text(value, "name"),
        cover_url: picture(&text(value, "image_url")),
        followers: number(value, "followers_count"),
        following: number(value, "following_count"),
        followed: flag(value, "is_following"),
        artists: artists
            .filter_map(|artist| entry(artist, Kind::Artist, String::new()))
            .collect(),
        playlists: playlists(value),
    }
}

fn read_people(value: &Value) -> Vec<Entry> {
    let people = list(value, "profiles").iter();
    people
        // Artists have a page of their own.
        .filter_map(|person| {
            let kind = Kind::of(&text(person, "uri"))?;
            matches!(kind, Kind::Profile | Kind::Artist)
                .then(|| entry(person, kind, String::new()))?
        })
        .collect()
}

fn read_friends(value: &Value) -> Vec<Activity> {
    let friends = list(value, "friends").iter().map(|friend| {
        let (user, track) = (&friend["user"], &friend["track"]);
        let time = number(friend, "timestamp") as i64 / 1000;
        Activity {
            uri: text(user, "uri"),
            name: text(user, "name"),
            cover_url: picture(&text(user, "image_url")),
            track: text(track, "uri"),
            title: text(track, "name"),
            artist: text(&track["artist"], "name"),
            track_cover: picture(&text(track, "imageUrl")),
            context: text(&track["context"], "uri"),
            context_name: text(&track["context"], "name"),
            time,
            playing: false,
        }
    });
    friends.filter(is_whole).collect()
}

/// The newer list only has addresses, the names have to be found.
fn read_feed(value: &Value) -> Vec<Activity> {
    let entities = list(value, "entities").iter().map(|entity| {
        let person = match &entity["userEntity"] {
            Value::Null => &entity["followEntity"],
            person => person,
        };
        let activity = &person["activity"];
        let when = field(activity, "timestamp");
        let time = when.as_str().and_then(seconds);
        Activity {
            uri: text(person, "uri"),
            name: text(person, "name"),
            track: text(activity, "entity_uri"),
            context: text(activity, "context_uri"),
            time: time.unwrap_or_default(),
            playing: flag(activity, "is_playing"),
            ..Default::default()
        }
    });
    entities.filter(is_whole).collect()
}

fn is_whole(friend: &Activity) -> bool {
    Kind::of(&friend.uri) == Some(Kind::Profile)
        && matches!(Kind::of(&friend.track), Some(Kind::Track | Kind::Episode))
}

/// Of a time such as `2026-12-28T10:00:00.123Z`.
fn seconds(time: &str) -> Option<i64> {
    let part = |from: usize, to: usize| time.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (part(0, 4)?, part(5, 7)?, part(8, 10)?);
    let (hour, minute, second) = (part(11, 13)?, part(14, 16)?, part(17, 19)?);
    if !(1..=12).contains(&month) || !(1970..3000).contains(&year) {
        return None;
    }
    // Years that start in March have the leap day at their end.
    let (year, month) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let leap = year / 4 - year / 100 + year / 400;
    let days = year * 365 + leap + (month * 153 + 2) / 5 + day - 1 - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

/// The id in a link to a Blend.
fn blend_in(link: &str) -> Option<String> {
    let link = link.trim();
    let id = match link.split_once("blend/taste-match/") {
        Some((_, rest)) => rest.split(['?', '/', '#']).next()?,
        None => {
            let (_, rest) = link.split_once("invitation")?;
            let rest = rest.trim_start_matches("-page");
            let (_, query) = rest.split_once('?')?;
            let mut parts = query.split(['&', '#']);
            parts.find_map(|part| {
                let (name, value) = part.split_once('=')?;
                matches!(name, "id" | "invitationId" | "invite").then_some(value)
            })?
        }
    };
    is_token(id).then(|| id.to_string())
}

/// Whether [`Client::blend`] can do something with it.
pub fn is_blend(link: &str) -> bool {
    link.contains("/blend/")
}

fn read_blend(value: &Value, id: &str) -> Result<Blend> {
    let kind = text(value, "page_type");
    let list = text(value, "playlist_uri");
    match kind.as_str() {
        kind if kind.starts_with("READY_TO_JOIN") => Ok(Blend::Open {
            id: id.to_string(),
            title: text(value, "title"),
        }),
        "MAX_MEMBERS" => Err(Error::Unavailable("This Blend is full".into())),
        "DELETED" => Err(Error::Unavailable("This Blend is gone".into())),
        "PENDING_INVITATION" => Err(Error::Unavailable(
            "Nobody has accepted this invitation yet".into(),
        )),
        _ if Kind::of(&list) == Some(Kind::Playlist) => Ok(Blend::Ready(list)),
        _ => Err(Error::Unavailable("This is not an open Blend".into())),
    }
}

/// The address of the profile of an account.
pub fn profile_of(user: &str) -> String {
    format!("spotify:user:{}", urlencoding::encode(user))
}

impl Client {
    pub async fn profile(&self, uri: &str) -> Result<Profile> {
        let path = format!(
            "{PROFILES}/{}?playlist_limit=50&artist_limit=10&episode_limit=0",
            user(uri)?
        );
        let profile = read_profile(&self.json(Method::GET, &path, None).await?, uri);
        match profile.name.is_empty() {
            true => Err(Error::Unavailable("This profile is not there".into())),
            false => Ok(profile),
        }
    }

    /// Who follows somebody, or whom they follow.
    pub async fn followers(&self, uri: &str, following: bool) -> Result<Vec<Entry>> {
        let which = if following { "following" } else { "followers" };
        let path = format!("{PROFILES}/{}/{which}", user(uri)?);
        Ok(read_people(&self.json(Method::GET, &path, None).await?))
    }

    pub async fn follow(&self, uri: &str, follow: bool) -> Result<()> {
        user(uri)?;
        let method = if follow { Method::POST } else { Method::DELETE };
        let body = json!({ "target_uris": [uri] });
        let path = "/socialgraph/v2/following?format=json";
        self.json(method, path, Some(body)).await?;
        Ok(())
    }

    /// What friends listen to, the latest first.
    pub async fn friends(&self) -> Result<Vec<Activity>> {
        let spclient = self.session.spclient();
        let parse = |answer: &[u8]| serde_json::from_slice::<Value>(answer).unwrap_or_default();
        let mut friends = match spclient.get_listening_activity(FRIENDS).await {
            Ok(answer) => read_feed(&parse(&answer)),
            Err(e) => {
                log::warn!("no listening activity: {e}");
                Vec::new()
            }
        };
        if friends.is_empty() {
            friends = read_friends(&parse(&spclient.get_buddylist().await?));
        } else {
            self.name_friends(&mut friends).await?;
        }
        friends.sort_by_key(|friend| (!friend.playing, std::cmp::Reverse(friend.time)));
        Ok(friends)
    }

    async fn name_friends(&self, friends: &mut [Activity]) -> Result<()> {
        // Profiles come one by one. Those who are followed are in one list.
        let own = profile_of(&self.user());
        let people = self.followers(&own, true).await.unwrap_or_default();
        let people = people.iter().map(|person| (user_name(&person.uri), person));
        let people: HashMap<String, &Entry> = people.collect();
        let things = friends
            .iter()
            .flat_map(|friend| [&friend.track, &friend.context]);
        let mut things: Vec<&str> = things
            .map(String::as_str)
            .filter(|uri| Kind::of(uri).is_some_and(|kind| kind != Kind::Profile))
            .collect();
        things.sort_unstable();
        things.dedup();
        let things = self.entries(&things).await?;
        let users: Vec<String> = friends.iter().map(|f| user_name(&f.uri)).collect();
        for (friend, user) in friends.iter_mut().zip(&users) {
            if let Some(person) = people.get(user) {
                friend.name.clone_from(&person.title);
                friend.cover_url.clone_from(&person.cover_url);
            }
            // The feed may have the account name instead.
            if friend.name == *user {
                friend.name.clear();
            }
        }
        let missing = friends.iter().zip(&users);
        let missing = missing.filter(|(friend, _)| friend.name.is_empty());
        let missing: Vec<String> = missing.map(|(_, user)| user.clone()).collect();
        let ask = |user: String| async move {
            let person = self.person(&user).await;
            (user, person)
        };
        let found = stream::iter(missing).map(ask).buffered(AT_ONCE);
        let found: HashMap<String, Option<Person>> = found.collect().await;
        for (friend, user) in friends.iter_mut().zip(&users) {
            if let Some(Some(person)) = found.get(user) {
                friend.name.clone_from(&person.name);
                friend.cover_url.clone_from(&person.cover_url);
            }
            if friend.name.is_empty() {
                friend.name.clone_from(user);
            }
            if let Some(track) = things.get(&friend.track) {
                friend.title.clone_from(&track.title);
                friend.artist.clone_from(&track.subtitle);
                friend.track_cover.clone_from(&track.cover_url);
            }
            if let Some(context) = things.get(&friend.context) {
                friend.context_name.clone_from(&context.title);
            }
        }
        Ok(())
    }

    /// Creates an invitation and returns the link to it.
    pub async fn invite_to_blend(&self) -> Result<String> {
        let path = format!("{BLEND}/v1/generate");
        let answer = self.json(Method::POST, &path, None).await?;
        let link = text(&answer, "invite");
        if link.starts_with("https://") {
            return Ok(link);
        }
        match is_token(&link) {
            true => Ok(format!("https://open.spotify.com/blend/taste-match/{link}")),
            false => Err(Error::Other("Spotify sent no invitation".into())),
        }
    }

    /// Looks at an invitation, also behind a short link.
    pub async fn blend(&self, link: &str) -> Result<Blend> {
        let link = link.trim().to_string();
        let link = crate::client::run_blocking(move || expand_short_link(&link)).await?;
        let id = blend_in(&link)
            .ok_or_else(|| Error::Unsupported("This is not an invitation to a Blend".into()))?;
        let path = format!("{BLEND}/v3/view-invitation/{id}");
        read_blend(&self.json(Method::GET, &path, None).await?, &id)
    }

    /// Returns the address of the common list.
    pub async fn join_blend(&self, id: &str) -> Result<String> {
        if !is_token(id) {
            return Err(Error::Unsupported("This is not a Blend".into()));
        }
        let path = format!("{BLEND}/v2/join/{id}");
        let list = text(&self.json(Method::PUT, &path, None).await?, "playlist_uri");
        id_in(&list, "playlist")?;
        Ok(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_profiles_in_both_spellings() {
        let snake = json!({
            "name": "Ida", "image_url": "https://i.scdn.co/image/a", "followers_count": 3,
            "is_following": true,
            "recently_played_artists": [{ "uri": "spotify:artist:1", "name": "Nova" }],
            "public_playlists": [
                { "uri": "spotify:playlist:1", "name": "Kitchen", "owner_name": "Ida" },
                { "uri": "spotify:nothing:1", "name": "Strange" },
            ],
        });
        let camel = json!({
            "name": "Ida", "imageUrl": "https://i.scdn.co/image/a", "followersCount": 3,
            "isFollowing": true,
            "recentlyPlayedArtists": [{ "uri": "spotify:artist:1", "name": "Nova" }],
            "publicPlaylists": [
                { "uri": "spotify:playlist:1", "name": "Kitchen", "ownerName": "Ida" },
            ],
        });
        let profile = read_profile(&snake, "spotify:user:ida");
        assert_eq!(profile, read_profile(&camel, "spotify:user:ida"));
        assert_eq!((profile.followers, profile.followed), (3, true));
        assert_eq!(profile.playlists[0].subtitle, "Ida");
    }

    #[test]
    fn reads_friends() {
        let old = json!({ "friends": [
            { "timestamp": 1_700_000_000_000i64,
              "user": { "uri": "spotify:user:ida", "name": "Ida" },
              "track": { "uri": "spotify:track:1", "name": "Tide",
                         "imageUrl": "https://i.scdn.co/image/b", "artist": { "name": "Nova" },
                         "context": { "uri": "spotify:playlist:1", "name": "Kitchen" } } },
            { "user": {} },
        ]});
        let friends = read_friends(&old);
        assert_eq!(friends.len(), 1);
        assert_eq!(
            (friends[0].time, friends[0].title.as_str()),
            (1_700_000_000, "Tide")
        );
        assert!(friends[0].track_cover.is_some());

        let new = json!({ "entities": [
            { "userEntity": { "uri": "spotify:user:ida", "activity": {
                "entityUri": "spotify:track:1", "contextUri": "spotify:album:1",
                "timestamp": "2023-11-14T22:13:20.5Z", "isPlaying": true } } },
            { "followEntity": { "uri": "spotify:user:max" } },
        ]});
        let friends = read_feed(&new);
        assert_eq!(friends.len(), 1);
        assert_eq!((friends[0].time, friends[0].playing), (1_700_000_000, true));
    }

    #[test]
    fn counts_seconds() {
        assert_eq!(seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(seconds("2024-02-29T00:00:01Z"), Some(1_709_164_801));
        for bad in ["", "yesterday", "2024-13-01T00:00:00Z", "2024-02"] {
            assert_eq!(seconds(bad), None, "{bad}");
        }
    }

    #[test]
    fn knows_users() {
        assert_eq!(user("spotify:user:ida").unwrap(), "ida");
        assert_eq!(user("spotify:user:%C3%A4").unwrap(), "%C3%A4");
        for bad in [
            "spotify:user:",
            "spotify:user:a%2Fb",
            "spotify:user:a:b",
            "x",
        ] {
            assert!(user(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_blends() {
        for link in [
            "https://open.spotify.com/blend/taste-match/ab1?si=x",
            "https://open.spotify.com/blend/invitation?id=ab1&x=y",
        ] {
            assert_eq!(blend_in(link).as_deref(), Some("ab1"), "{link}");
        }
        assert_eq!(blend_in("https://open.spotify.com/blend/invitation"), None);
        let page = |kind: &str| json!({ "pageType": kind, "playlistUri": "spotify:playlist:1" });
        let open = read_blend(&page("READY_TO_JOIN_EMPTY_BLEND"), "a");
        assert!(matches!(open, Ok(Blend::Open { .. })));
        let ready = read_blend(&page("ALREADY_JOINED"), "a").unwrap();
        assert_eq!(ready, Blend::Ready("spotify:playlist:1".into()));
        assert!(read_blend(&page("MAX_MEMBERS"), "a").is_err());
    }
}
