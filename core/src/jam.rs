//! Listening together. Spotify documents none of this; the addresses and
//! fields are what others found out about its apps, so any of it may stop to
//! work. What is missing in an answer is left out.

use std::time::Duration;

use http::header::{HeaderMap, HeaderValue};
use http::Method;
use librespot_core::error::ErrorKind;
use serde_json::{json, Value};

use crate::client::Client;
use crate::connect::{command, Order};
use crate::error::{Error, Result};
use crate::uri::expand_short_link;
use crate::web::{field, flag, is_token, list, number, picture, text};

const V2: &str = "/social-connect/v2/sessions";
const V3: &str = "/social-connect/v3/sessions";
const KIND: &str = "spotify:socialsession:";
/// For somebody whose name Spotify does not tell.
const NOBODY: &str = "Someone";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Member {
    pub id: String,
    /// Empty if Spotify did not send it. Never the id.
    pub name: String,
    pub cover_url: Option<String>,
    pub host: bool,
    /// The one who is signed in here.
    pub this: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Jam {
    pub id: String,
    /// What others need to join.
    pub token: String,
    /// Whether this account is the host.
    pub own: bool,
    pub members: Vec<Member>,
    /// Guests can only add songs.
    pub queue_only: bool,
    /// Guests may change the volume of the host.
    pub volume: bool,
    /// The music also comes from this device, not only from the host's.
    pub here: bool,
    /// The host's device.
    pub device: String,
    pub device_name: String,
    /// Whether Spotify said so about `here`.
    pub listening: Option<bool>,
    /// Orders the updates.
    pub time: u64,
}

/// How it ended for this account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Left,
    Removed,
    Ended,
}

#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// What there is after connecting.
    Now(Option<Box<Jam>>),
    Update {
        jam: Box<Jam>,
        /// It has only just begun, or this account has only just joined.
        begins: bool,
    },
    Over {
        /// Empty if Spotify did not send it.
        id: String,
        how: Ending,
    },
}

/// Settings may come as `true` or as "ENABLED".
fn enabled(value: &Value, name: &str) -> bool {
    let value = field(value, name);
    let text = value.as_str().unwrap_or_default();
    value
        .as_bool()
        .unwrap_or(text.eq_ignore_ascii_case("enabled"))
}

impl Member {
    fn read(value: &Value, host: &str, user: &str) -> Self {
        let id = text(value, "id");
        let username = text(value, "username");
        let id = if id.is_empty() { username.clone() } else { id };
        let name = text(value, "display_name");
        let covers = ["large_image_url", "image_url"].map(|name| picture(&text(value, name)));
        Self {
            // Without a name, Spotify may repeat the id.
            name: if name == id || name == username {
                String::new()
            } else {
                name
            },
            cover_url: covers.into_iter().flatten().next(),
            host: !id.is_empty() && id == host,
            this: flag(value, "is_current_user") || id == user || username == user,
            id,
        }
    }
}

impl Jam {
    pub fn link(&self) -> String {
        format!("https://open.spotify.com/socialsession/{}", self.token)
    }

    pub fn host(&self) -> Option<&Member> {
        self.members.iter().find(|member| member.host)
    }

    fn read(value: &Value, user: &str) -> Option<Self> {
        let id = text(value, "session_id");
        if !is_token(&id) {
            return None;
        }
        let needed = ["session_members", "session_owner_id", "join_session_token"];
        let missing = needed.map(|name| field(value, name).is_null().then_some(name));
        let missing: Vec<_> = missing.into_iter().flatten().collect();
        if !missing.is_empty() {
            log::info!("a Jam without {}", missing.join(", "));
        }
        let host = text(value, "session_owner_id");
        let members = list(value, "session_members").iter();
        let members: Vec<_> = members.map(|m| Member::read(m, &host, user)).collect();
        let token = Some(text(value, "join_session_token"))
            .filter(|token| is_token(token))
            .or_else(|| token_in(&text(value, "join_session_uri")))
            .or_else(|| token_in(&text(value, "join_session_url")));
        let device = field(value, "host_device_info");
        let active = text(value, "host_active_device_id");
        let listening = field(value, "is_listening").as_bool();
        Some(Self {
            id,
            token: token.unwrap_or_default(),
            own: flag(value, "is_session_owner") || host == user,
            members,
            queue_only: enabled(value, "queue_only_mode"),
            volume: enabled(value, "participant_volume_control"),
            here: listening.unwrap_or(true),
            listening,
            device: if active.is_empty() {
                text(device, "device_id")
            } else {
                active
            },
            device_name: text(device, "device_name"),
            time: number(value, "timestamp"),
        })
    }

    /// Spotify keeps a session for everybody who plays something. It is a Jam
    /// only once others can come.
    fn is_open(&self, value: &Value) -> bool {
        if let Some(active) = field(value, "active").as_bool() {
            return active;
        }
        let kind = field(value, "initial_session_type");
        let remote = kind.as_str().is_some_and(|kind| kind.starts_with("REMOTE"))
            || matches!(kind.as_u64(), Some(4 | 5));
        !self.own || self.members.len() > 1 || remote
    }

    /// Takes an update of the same Jam, which may leave things out. Returns
    /// whether it was not older.
    pub fn follow(&mut self, mut new: Self) -> bool {
        if new.time != 0 && new.time < self.time {
            return false;
        }
        new.here = new.listening.unwrap_or(self.here);
        if new.members.is_empty() {
            new.members = std::mem::take(&mut self.members);
        }
        for member in &mut new.members {
            let known = self.members.iter().find(|known| known.id == member.id);
            let Some(known) = known else { continue };
            if member.name.is_empty() {
                member.name.clone_from(&known.name);
            }
            if member.cover_url.is_none() {
                member.cover_url.clone_from(&known.cover_url);
            }
        }
        let keep = |new: &mut String, old: &mut String| {
            if new.is_empty() {
                std::mem::swap(new, old);
            }
        };
        keep(&mut new.token, &mut self.token);
        if new.device.is_empty() || new.device == self.device {
            keep(&mut new.device_name, &mut self.device_name);
        }
        keep(&mut new.device, &mut self.device);
        *self = new;
        true
    }
}

impl News {
    /// What Spotify pushes when something about a Jam has changed.
    pub(crate) fn read(payload: &str, user: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(payload).ok()?;
        let session = field(&value, "session");
        let reason = field(&value, "reason");
        // The numbers of the same names.
        let reason = match (reason.as_str(), reason.as_u64()) {
            (Some(reason), _) => reason,
            (_, Some(1)) => "NEW_SESSION",
            (_, Some(4)) => "SESSION_DELETED",
            (_, Some(5)) => "YOU_LEFT",
            (_, Some(6)) => "YOU_WERE_KICKED",
            (_, Some(7)) => "YOU_JOINED",
            _ => "",
        };
        log::info!("news about a Jam: {reason}");
        let over = |how| {
            let id = text(session, "session_id");
            Some(Self::Over { id, how })
        };
        match reason {
            "SESSION_DELETED" => return over(Ending::Ended),
            "YOU_LEFT" => return over(Ending::Left),
            "YOU_WERE_KICKED" => return over(Ending::Removed),
            _ => {}
        }
        let jam = Jam::read(session, user)?;
        let begins = matches!(reason, "NEW_SESSION" | "YOU_JOINED") && jam.is_open(session);
        Some(Self::Update {
            jam: Box::new(jam),
            begins,
        })
    }
}

/// The token in a link to a Jam.
pub fn token_in(link: &str) -> Option<String> {
    let link = link.trim();
    let token = link.strip_prefix(KIND).or_else(|| {
        let (_, rest) = link.split_once("open.spotify.com/")?;
        rest.split_once("socialsession/").map(|(_, token)| token)
    })?;
    let token = token.split(['/', '?', '#']).next()?;
    is_token(token).then(|| token.to_string())
}

fn kind(error: &Error) -> Option<ErrorKind> {
    match error {
        Error::Spotify(e) => Some(e.kind),
        _ => None,
    }
}

/// Says what went wrong in the words of a Jam.
fn explained(error: Error) -> Error {
    let text = match kind(&error) {
        Some(ErrorKind::NotFound) => "The Jam has ended",
        Some(ErrorKind::InvalidArgument) => "This invite does not work any more",
        Some(ErrorKind::PermissionDenied) => "Spotify did not allow this",
        _ => return error,
    };
    log::info!("about a Jam: {error}");
    Error::Unavailable(text.into())
}

/// A UUID of version 4.
fn random_id() -> String {
    let mut bytes: [u8; 16] = rand::random();
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let (a, b, c) = (&hex[..8], &hex[8..12], &hex[12..16]);
    format!("{a}-{b}-{c}-{}-{}", &hex[16..20], &hex[20..])
}

impl Client {
    async fn ask_jam(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let mut headers = HeaderMap::new();
        // The music of a Jam goes to the device behind this connection.
        if let Ok(id) = HeaderValue::from_str(&self.session.connection_id()) {
            if !id.is_empty() {
                headers.insert("x-spotify-connection-id", id);
            }
        }
        self.json_with(method, path, body, headers).await
    }

    fn read_jam(&self, value: &Value) -> Result<Jam> {
        Jam::read(value, &self.user())
            .ok_or_else(|| Error::Other("Spotify sent an unknown answer about the Jam".into()))
    }

    /// The connection that a Jam needs may still be on its way.
    async fn wait_for_connection(&self) {
        for _ in 0..25 {
            if !self.session.connection_id().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        log::warn!("a Jam without the connection for devices");
    }

    /// The Jam this account is in.
    pub async fn jam(&self) -> Result<Option<Jam>> {
        let path = format!("{V2}/current");
        match self.ask_jam(Method::GET, &path, None).await {
            Ok(value) => {
                let jam = self.read_jam(&value)?;
                Ok(jam.is_open(&value).then_some(jam))
            }
            Err(e) if kind(&e) == Some(ErrorKind::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub async fn start_jam(&self) -> Result<Jam> {
        self.wait_for_connection().await;
        let device = self.device_id();
        let path =
            format!("{V2}/current_or_new?activate=true&local_device_id={device}&type=REMOTE");
        let answer = self.ask_jam(Method::GET, &path, None).await;
        self.read_jam(&answer.map_err(explained)?)
    }

    /// Joins with a link, also a short one.
    pub async fn join_jam(&self, link: &str) -> Result<Jam> {
        let link = link.trim().to_string();
        let link = crate::client::run_blocking(move || expand_short_link(&link)).await?;
        let token = token_in(&link)
            .ok_or_else(|| Error::Unsupported("This is not an invite to a Jam".into()))?;
        self.wait_for_connection().await;
        let mut here = true;
        let mut answer = self.join(&token, "LISTEN_AND_CONTROL").await;
        if matches!(&answer, Err(e) if kind(e) == Some(ErrorKind::PermissionDenied)) {
            // Then the music comes from the host's device alone.
            here = false;
            answer = self.join(&token, "CONTROL").await;
        }
        let answer = answer.map_err(explained)?;
        let mut jam = match Jam::read(&answer, &self.user()) {
            Some(jam) if !jam.members.is_empty() => jam,
            _ => {
                let gone = || Error::Unavailable("The Jam has ended".into());
                self.jam().await?.ok_or_else(gone)?
            }
        };
        jam.here &= here;
        Ok(jam)
    }

    async fn join(&self, token: &str, control: &str) -> Result<Value> {
        let device = self.device_id();
        let body = json!({
            "join_token": token,
            "join_type": "deeplinking",
            "playback_control": control,
            "local_device_id": device,
            "join_attempt_id": random_id(),
            "permission_mode": "FULL",
        });
        let path = format!("{V3}/join");
        match self.ask_jam(Method::POST, &path, Some(body)).await {
            // The older way, where the newer one is not there.
            Err(e) if kind(&e) == Some(ErrorKind::NotFound) => {
                let control = control.to_lowercase();
                let path = format!(
                    "{V2}/join/{token}?playback_control={control}\
                     &join_type=deeplinking&local_device_id={device}"
                );
                self.ask_jam(Method::POST, &path, Some(json!({}))).await
            }
            answer => answer,
        }
    }

    /// Ends an own Jam for all, or leaves the one of somebody else.
    pub async fn leave_jam(&self, jam: &Jam) -> Result<()> {
        let path = format!("{V3}/{}", jam.id);
        let answer = if jam.own {
            self.ask_jam(Method::DELETE, &path, None).await
        } else {
            let path = format!("{path}/leave");
            self.ask_jam(Method::POST, &path, Some(json!({}))).await
        };
        match answer {
            // It is over already.
            Err(e) if kind(&e) == Some(ErrorKind::NotFound) => Ok(()),
            answer => answer.map(drop).map_err(explained),
        }
    }

    pub async fn remove_from_jam(&self, jam: &Jam, member: &str) -> Result<()> {
        if !is_token(member) {
            return Err(Error::Unsupported(
                "Spotify does not say who this is".into(),
            ));
        }
        let path = format!("{V3}/{}/member/{member}/kick", jam.id);
        let answer = self.ask_jam(Method::POST, &path, Some(json!({}))).await;
        answer.map(drop).map_err(explained)
    }

    /// Whether guests can only add songs.
    pub async fn set_jam_queue_only(&self, on: bool) -> Result<()> {
        let to = if on { "enabled" } else { "disabled" };
        self.set_jam("queue_only_mode", to).await
    }

    /// Whether guests may change the volume of the host.
    pub async fn set_jam_volume(&self, on: bool) -> Result<()> {
        let to = if on { "ENABLED" } else { "DISABLED" };
        self.set_jam("volume_control", to).await
    }

    async fn set_jam(&self, what: &str, to: &str) -> Result<()> {
        let path = format!("{V2}/current/{what}/{to}");
        let answer = self.ask_jam(Method::PUT, &path, Some(json!({}))).await;
        answer.map(drop).map_err(explained)
    }

    /// What a guest wants the Jam to play. It then comes back to all members
    /// as orders to their devices.
    pub async fn order_in_jam(&self, jam: &Jam, order: &Order) -> Result<()> {
        let device = self.device_id();
        let mut body = command(order);
        body["command"]["logging_params"] = json!({ "device_identifier": device });
        let path = format!("{V2}/{}/commands/from/{device}", jam.id);
        let answer = self.ask_jam(Method::POST, &path, Some(body)).await;
        answer.map(drop).map_err(explained)
    }

    /// Finds the names that did not come along.
    pub async fn name_members(&self, jam: &mut Jam) {
        for member in jam.members.iter_mut().filter(|m| m.name.is_empty()) {
            let person = self.person(&member.id).await.unwrap_or_default();
            member.name = match person.name.is_empty() || person.name == member.id {
                true => NOBODY.into(),
                false => person.name,
            };
            member.cover_url = member.cover_url.take().or(person.cover_url);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = r#"{"session_id":"ab1","join_session_token":"tok",
        "timestamp":"20","session_owner_id":"m1","is_session_owner":false,"is_listening":true,
        "queue_only_mode":true,"participantVolumeControl":"ENABLED",
        "host_device_info":{"device_id":"d1","device_name":"Kitchen"},
        "session_members":[
            {"id":"m1","username":"mara77","display_name":"Mara","image_url":"https://i.scdn.co/a"},
            {"id":"me","display_name":"me","is_current_user":true}, {}],"new":1}"#;

    fn jam() -> Jam {
        Jam::read(&serde_json::from_str(ANSWER).unwrap(), "me").unwrap()
    }

    fn update(reason: Value, session: Value) -> Option<News> {
        let payload = json!({ "reason": reason, "session": session });
        News::read(&payload.to_string(), "me")
    }

    #[test]
    fn reads_jams() {
        let jam = jam();
        assert_eq!(jam.host().unwrap().name, "Mara");
        assert!(jam.host().unwrap().cover_url.is_some());
        // An id is not a name.
        assert!(jam.members[1].this && jam.members[1].name.is_empty());
        assert!(!jam.own && jam.queue_only && jam.volume && jam.here);
        assert_eq!((jam.device.as_str(), jam.time), ("d1", 20));
        assert_eq!(token_in(&jam.link()).as_deref(), Some("tok"));
        for bad in [json!({}), json!(null), json!({ "session_id": "../x" })] {
            assert!(Jam::read(&bad, "me").is_none(), "{bad}");
        }
    }

    #[test]
    fn reads_the_other_spelling() {
        let value = json!({
            "sessionId": "ab1", "sessionOwnerId": "me",
            "joinSessionUri": "spotify:socialsession:tok",
            "hostActiveDeviceId": "d2", "queueOnlyMode": "disabled",
            "sessionMembers": [{ "id": "me", "displayName": "Ida" }],
        });
        let jam = Jam::read(&value, "me").unwrap();
        assert!(jam.own && !jam.queue_only);
        assert_eq!((jam.token.as_str(), jam.device.as_str()), ("tok", "d2"));
        assert_eq!(jam.members[0].name, "Ida");
        // Only a session in the background.
        assert!(!jam.is_open(&value));
        assert!(jam.is_open(&json!({ "active": true })));
        assert!(jam.is_open(&json!({ "initialSessionType": "REMOTE" })));
    }

    #[test]
    fn follows_updates() {
        let mut jam = jam();
        let less = json!({ "session_id": "ab1", "timestamp": 30,
            "session_members": [{ "id": "m1" }, { "id": "m3", "display_name": "Jo" }] });
        assert!(jam.follow(Jam::read(&less, "me").unwrap()));
        let names: Vec<_> = jam.members.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Mara", "Jo"]);
        assert_eq!(jam.token, "tok");
        assert_eq!(jam.device_name, "Kitchen");
        let old = json!({ "session_id": "ab1", "timestamp": 25 });
        assert!(!jam.follow(Jam::read(&old, "me").unwrap()));
    }

    #[test]
    fn reads_pushes() {
        let session = json!({ "session_id": "ab1", "session_owner_id": "m1" });
        for (reason, how) in [
            (json!("SESSION_DELETED"), Ending::Ended),
            (json!(5), Ending::Left),
            (json!("YOU_WERE_KICKED"), Ending::Removed),
        ] {
            let id = "ab1".into();
            assert_eq!(
                update(reason, session.clone()),
                Some(News::Over { id, how })
            );
        }
        let begins = |reason| match update(reason, session.clone()) {
            Some(News::Update { begins, .. }) => begins,
            other => panic!("{other:?}"),
        };
        assert!(begins(json!("YOU_JOINED")));
        assert!(!begins(json!("USER_JOINED")));
        // One that nobody knows yet is still an update.
        assert!(!begins(json!("SOMETHING_NEW")));
        assert_eq!(update(json!("USER_JOINED"), json!(null)), None);
        assert_eq!(News::read("no json", "me"), None);
    }

    #[test]
    fn finds_tokens() {
        for (link, token) in [
            (
                "https://open.spotify.com/socialsession/a-B_1?si=x",
                Some("a-B_1"),
            ),
            (
                "https://open.spotify.com/intl-de/socialsession/a1/",
                Some("a1"),
            ),
            ("spotify:socialsession:a1", Some("a1")),
            ("spotify:socialsession:a1?si=x", Some("a1")),
            ("https://open.spotify.com/album/abc", None),
            ("https://example.com/socialsession/abc", None),
            ("hello", None),
        ] {
            assert_eq!(token_in(link).as_deref(), token, "{link}");
        }
    }

    #[test]
    fn makes_ids_of_version_4() {
        let id = random_id();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert_ne!(id, random_id());
    }
}
