//! The account of spotiplayer, which has nothing to do with the one at
//! Spotify: signing in, and what all devices of the user share. It lives at
//! Supabase; `supabase/` has the other end. All blocking.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::auth::unix_now;
use crate::realtime::Way;
use crate::redirect::{random_text, Challenge, Redirect};
use crate::vault::Secret;
use crate::{http, Error, Result};

const SERVER: &str = "https://cmckphcavujmjuazsbjq.supabase.co";
/// Not a secret: it only says which project is meant. What somebody may see
/// is decided by the server.
const KEY: &str = "sb_publishable_dlmCA0cn4K230WEiJJliAQ_-VShvSF2";
const REDIRECT_PORT: u16 = 8899;
const REDIRECT_PATH: &str = "/account";
/// How many saves are fetched with one request.
const AT_ONCE: usize = 10;

/// Ways to sign in with the browser, and their names.
pub const PROVIDERS: [(&str, &str); 5] = [
    ("google", "Google"),
    ("github", "GitHub"),
    ("gitlab", "GitLab"),
    ("discord", "Discord"),
    ("apple", "Apple"),
];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct User {
    pub id: String,
    pub email: String,
    pub name: String,
    /// Signs in with a password, not with another service.
    pub password: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Session {
    access_token: String,
    refresh_token: String,
    /// Unix seconds.
    expires_at: u64,
    user: User,
}

/// Which ways to sign in the server offers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ways {
    /// Places in [`PROVIDERS`].
    pub providers: Vec<usize>,
    /// With an e-mail address and a password.
    pub password: bool,
}

/// Something that is kept, and how often it was changed.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Save {
    pub name: String,
    pub version: i64,
    pub data: Value,
}

pub struct Cloud {
    kept: Secret,
    server: String,
    session: Mutex<Option<Session>>,
    /// There may be a sign-in that could not be read yet.
    unread: AtomicBool,
}

/// A device of the user that takes orders.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Computer {
    pub id: String,
    pub name: String,
}

/// Something to download.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Task {
    pub id: String,
    pub uri: String,
    pub title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    New,
    Taken,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Sent {
    pub device: String,
    pub title: String,
    pub state: State,
}

pub(crate) fn read<T: DeserializeOwned>(answer: Value) -> Result<T> {
    serde_json::from_value(answer)
        .map_err(|_| Error::Other("unreadable answer of the server".into()))
}

/// A name for this device that says nothing about it.
pub fn new_device() -> String {
    format!("{:032x}", rand::random::<u128>())
}

/// What the server says went wrong. Never the whole answer, as it may have
/// tokens in it.
fn refusal(status: u16, body: &str) -> String {
    let json: Value = serde_json::from_str(body).unwrap_or_default();
    ["msg", "error_description", "message"]
        .iter()
        .find_map(|key| json[key].as_str())
        .map_or_else(
            || format!("the server answered with {status}"),
            str::to_string,
        )
}

fn parse(status: u16, body: &str) -> Result<Value> {
    if status >= 400 {
        return Err(Error::Other(refusal(status, body)));
    }
    if body.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(body).map_err(|_| Error::Other("unreadable answer of the server".into()))
}

impl Session {
    fn read(answer: &Value) -> Result<Self> {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        let user = &answer["user"];
        let details = &user["user_metadata"];
        let name = ["full_name", "name", "user_name"]
            .iter()
            .map(|key| text(&details[key]))
            .find(|name| !name.is_empty());
        let session = Self {
            access_token: text(&answer["access_token"]),
            refresh_token: text(&answer["refresh_token"]),
            expires_at: unix_now() + answer["expires_in"].as_u64().unwrap_or(3600),
            user: User {
                id: text(&user["id"]),
                email: text(&user["email"]),
                name: name.unwrap_or_default(),
                password: user["app_metadata"]["provider"] == "email",
            },
        };
        let empty = |text: &String| text.is_empty();
        if [
            &session.access_token,
            &session.refresh_token,
            &session.user.id,
        ]
        .into_iter()
        .any(empty)
        {
            return Err(Error::SignIn("the sign-in was not completed".into()));
        }
        Ok(session)
    }
}

fn system() -> &'static str {
    match std::env::consts::OS {
        system @ ("android" | "windows" | "linux") => system,
        _ => "other",
    }
}

/// That the app is used, and which parts of it. Nothing in it says by whom.
#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub app: &'static str,
    /// `spotify`, `youtube` or `none`.
    pub source: &'static str,
    pub account: bool,
    pub fresh: bool,
    /// Days since the last report.
    pub gap: Option<i64>,
    /// What was used, and how many days ago that was reported before.
    pub features: BTreeMap<String, Option<i64>>,
}

/// Needs no account and does not mention it.
pub fn report(report: &Report) -> Result<()> {
    send_to(SERVER, "report", report)
}

/// Where the app failed. Nothing in it says for whom.
#[derive(Clone, Debug, Serialize)]
pub struct Crash {
    pub app: String,
    /// The whole app ended.
    pub fatal: bool,
    /// The line in the source code.
    pub place: String,
    pub reason: String,
}

pub fn report_crash(crash: &Crash) -> Result<()> {
    send_to(SERVER, "report_crash", crash)
}

fn send_to(server: &str, function: &str, what: &impl Serialize) -> Result<()> {
    let mut body = serde_json::to_value(what).map_err(|e| Error::Other(e.to_string()))?;
    body["system"] = system().into();
    let url = format!("{server}/rest/v1/rpc/{function}");
    let (status, answer) = http::json(&url, &[("apikey", KEY)], Some(&body))?;
    parse(status, &answer).map(|_| ())
}

fn channels(server: &str) -> String {
    format!("{}/realtime/v1/websocket", server.replacen("http", "ws", 1))
}

/// The way to a channel that needs no account.
pub(crate) fn open_way(topic: &str) -> Way {
    Way {
        server: channels(SERVER),
        key: KEY.into(),
        topic: topic.into(),
        token: None,
        until: 0,
    }
}

impl Cloud {
    /// The sign-in is kept at `path`. Waits only for a moment until it is read,
    /// see [`Cloud::unread`].
    pub fn new(path: PathBuf) -> Arc<Self> {
        let cloud = Arc::new(Self::unopened(Secret::new(path), SERVER));
        let (done, read) = mpsc::channel();
        let reads = cloud.clone();
        std::thread::spawn(move || {
            reads.read();
            let _ = done.send(());
        });
        let _ = read.recv_timeout(Duration::from_millis(500));
        cloud
    }

    fn unopened(kept: Secret, server: &str) -> Self {
        Self {
            kept,
            server: server.into(),
            session: Mutex::default(),
            unread: AtomicBool::new(true),
        }
    }

    #[cfg(test)]
    pub(crate) fn at(path: PathBuf, server: &str) -> Self {
        let cloud = Self::unopened(Secret::new(path), server);
        cloud.read();
        cloud
    }

    /// Whether it is still open if somebody is signed in, as the system's key
    /// storage is locked or slow. [`Cloud::read`] tries again.
    pub fn unread(&self) -> bool {
        self.unread.load(Ordering::Relaxed)
    }

    pub fn read(&self) {
        if !self.unread() {
            return;
        }
        match self.kept.load() {
            Ok(found) => {
                let mut session = self.session();
                // Somebody may have signed in or out meanwhile.
                if self.unread.swap(false, Ordering::Relaxed) {
                    *session = found;
                }
            }
            Err(e) => log::info!("cannot read the sign-in of the account: {e}"),
        }
    }

    fn session(&self) -> MutexGuard<'_, Option<Session>> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn user(&self) -> Option<User> {
        self.session().as_ref().map(|session| session.user.clone())
    }

    fn set(&self, kept: &mut Option<Session>, session: Session) -> Result<User> {
        self.kept.save(&session)?;
        self.unread.store(false, Ordering::Relaxed);
        let user = session.user.clone();
        *kept = Some(session);
        Ok(user)
    }

    fn forget(&self, kept: &mut Option<Session>) {
        *kept = None;
        self.unread.store(false, Ordering::Relaxed);
        if let Err(e) = self.kept.remove() {
            log::warn!("cannot remove the sign-in: {e}");
        }
    }

    /// Without a user.
    fn ask(&self, path: &str, body: Option<&Value>) -> Result<Value> {
        let url = format!("{}{path}", self.server);
        let (status, body) = http::json(&url, &[("apikey", KEY)], body)?;
        parse(status, &body)
    }

    pub fn ways(&self) -> Result<Ways> {
        let answer = self.ask("/auth/v1/settings", None)?;
        let on = |name: &str| answer["external"][name].as_bool() == Some(true);
        let providers = PROVIDERS.iter().enumerate();
        Ok(Ways {
            providers: providers
                .filter(|(_, provider)| on(provider.0))
                .map(|(index, _)| index)
                .collect(),
            // Otherwise it would send e-mails to check the addresses.
            password: on("email") && answer["mailer_autoconfirm"] == true,
        })
    }

    /// Signs in with the browser, which `open` shows. New users get an account.
    pub fn sign_in(
        &self,
        provider: &str,
        cancel: &CancellationToken,
        open: &dyn Fn(&str),
    ) -> Result<User> {
        let proof = Challenge::new();
        let state = random_text(16);
        let back = format!("http://127.0.0.1:{REDIRECT_PORT}{REDIRECT_PATH}?state={state}");
        let url = format!(
            "{}/auth/v1/authorize?provider={provider}&redirect_to={}\
             &code_challenge={}&code_challenge_method=s256",
            self.server,
            urlencoding::encode(&back),
            proof.challenge,
        );
        let waiting = Redirect::listen("spotiplayer", REDIRECT_PORT, REDIRECT_PATH, &state)?;
        open(&url);
        let code = waiting.code(cancel).map_err(|e| match e {
            // `keep_ways_apart` refused it.
            Error::SignIn(why) if why.contains("Database error") => {
                Error::SignIn("sign in with the password of this address".into())
            }
            e => e,
        })?;
        let body = json!({"auth_code": code, "code_verifier": proof.verifier});
        let answer = self.ask("/auth/v1/token?grant_type=pkce", Some(&body))?;
        self.set(&mut self.session(), Session::read(&answer)?)
    }

    fn with_password(&self, path: &str, email: &str, password: &str) -> Result<User> {
        let body = json!({"email": email, "password": password});
        let answer = self.ask(path, Some(&body))?;
        self.set(&mut self.session(), Session::read(&answer)?)
    }

    pub fn enter_password(&self, email: &str, password: &str) -> Result<User> {
        self.with_password("/auth/v1/token?grant_type=password", email, password)
    }

    pub fn create_account(&self, email: &str, password: &str) -> Result<User> {
        self.with_password("/auth/v1/signup", email, password)
    }

    /// Sets another password with the recovery code, which is used up then.
    pub fn recover(&self, email: &str, code: &str, password: &str) -> Result<User> {
        let body = json!({"email": email, "code": code, "password": password});
        self.ask("/rest/v1/rpc/recover", Some(&body))?;
        self.enter_password(email, password)
    }

    /// Lets one back in without the password. The one before is void.
    pub fn new_recovery_code(&self) -> Result<String> {
        let code = self.call("/rest/v1/rpc/new_recovery_code", Some(&json!({})))?;
        let code = code.as_str().map(str::to_string);
        code.ok_or_else(|| Error::Other("unreadable answer of the server".into()))
    }

    /// A token that is still valid for a while. `old` was refused.
    fn token(&self, old: Option<&str>) -> Result<String> {
        self.read();
        if self.unread() {
            return Err(Error::Other("the system's key storage is locked".into()));
        }
        // Held while it is renewed, as each one can only be used once.
        let mut kept = self.session();
        let session = kept
            .as_ref()
            .ok_or_else(|| Error::SignIn("not signed in".into()))?;
        let refused = old == Some(session.access_token.as_str());
        if !refused && session.expires_at > unix_now() + 60 {
            return Ok(session.access_token.clone());
        }
        let url = format!("{}/auth/v1/token?grant_type=refresh_token", self.server);
        let body = json!({"refresh_token": session.refresh_token});
        let (status, answer) = http::json(&url, &[("apikey", KEY)], Some(&body))?;
        // The account is gone, or the user signed out everywhere.
        if matches!(status, 400 | 401 | 403 | 404) {
            log::warn!("signed out: {}", refusal(status, &answer));
            self.forget(&mut kept);
            return Err(Error::SignIn("sign in again to go on syncing".into()));
        }
        let session = Session::read(&parse(status, &answer)?)?;
        let token = session.access_token.clone();
        self.set(&mut kept, session)?;
        Ok(token)
    }

    /// As the user who is signed in.
    pub(crate) fn call(&self, path: &str, body: Option<&Value>) -> Result<Value> {
        let url = format!("{}{path}", self.server);
        let send = |token: &str| {
            let bearer = format!("Bearer {token}");
            http::json(&url, &[("apikey", KEY), ("Authorization", &bearer)], body)
        };
        let token = self.token(None)?;
        let (status, answer) = send(&token)?;
        if status != 401 {
            return parse(status, &answer);
        }
        let (status, answer) = send(&self.token(Some(&token))?)?;
        parse(status, &answer)
    }

    /// Only this device. Works without a connection, too.
    pub fn sign_out(&self) {
        if let Err(e) = self.call("/auth/v1/logout?scope=local", Some(&json!({}))) {
            log::warn!("the server does not know about signing out: {e}");
        }
        self.forget(&mut self.session());
    }

    /// Removes the account and everything the server has of it.
    pub fn delete_account(&self) -> Result<()> {
        self.call("/rest/v1/rpc/delete_account", Some(&json!({})))?;
        self.forget(&mut self.session());
        Ok(())
    }

    /// Tells about this device, and learns the versions of all saves.
    pub fn look(&self, device: &str, app: &str) -> Result<HashMap<String, i64>> {
        #[derive(Deserialize)]
        struct Row {
            name: String,
            version: i64,
        }
        let body = json!({"device": device, "system": system(), "app": app});
        let rows = self.call("/rest/v1/rpc/look", Some(&body))?;
        let rows: Vec<Row> = serde_json::from_value(rows)
            .map_err(|_| Error::Other("unreadable answer of the server".into()))?;
        Ok(rows.into_iter().map(|r| (r.name, r.version)).collect())
    }

    pub fn fetch(&self, names: &[String]) -> Result<Vec<Save>> {
        let mut found = Vec::new();
        for names in names.chunks(AT_ONCE) {
            let names: Vec<String> = names.iter().map(|name| format!("\"{name}\"")).collect();
            let names = format!("in.({})", names.join(","));
            let path = format!(
                "/rest/v1/saves?select=name,version,data&name={}",
                urlencoding::encode(&names)
            );
            let saves: Vec<Save> = serde_json::from_value(self.call(&path, None)?)
                .map_err(|_| Error::Other("unreadable answer of the server".into()))?;
            found.extend(saves);
        }
        Ok(found)
    }

    /// Stores what was made from the version `base`, or 0 for something new.
    /// `None` if another device was faster.
    pub fn keep(&self, name: &str, data: &Value, base: i64) -> Result<Option<i64>> {
        let body = json!({"name": name, "data": data, "base": base});
        Ok(self.call("/rest/v1/rpc/keep", Some(&body))?.as_i64())
    }

    /// Days whose beginning one can go back to, like 2027-01-31, latest first.
    pub fn days(&self) -> Result<Vec<String>> {
        let days = self.call("/rest/v1/rpc/copied_days", Some(&json!({})))?;
        serde_json::from_value(days)
            .map_err(|_| Error::Other("unreadable answer of the server".into()))
    }

    /// Devices that take orders from the others.
    pub fn computers(&self) -> Result<Vec<Computer>> {
        read(self.call(
            "/rest/v1/devices?select=id,name&name=not.is.null&order=seen_at.desc",
            None,
        )?)
    }

    /// Lets the others work this device under this name, or no longer.
    pub fn offer(&self, device: &str, name: Option<&str>) -> Result<()> {
        let body = json!({"device": device, "name": name, "desk": null});
        self.call("/rest/v1/rpc/offer", Some(&body)).map(drop)
    }

    /// The way to the channel of the devices of this user.
    pub fn way(&self) -> Result<Way> {
        let token = self.token(None)?;
        let session = self.session();
        let session = session
            .as_ref()
            .ok_or_else(|| Error::SignIn("not signed in".into()))?;
        Ok(Way {
            server: channels(&self.server),
            key: KEY.into(),
            topic: format!("desk:{}", session.user.id),
            token: Some(token),
            until: session.expires_at,
        })
    }

    /// Asks another device to download this.
    pub fn send_order(&self, device: &str, uri: &str, title: &str) -> Result<()> {
        let body = json!({"device": device, "uri": uri, "title": title});
        self.call("/rest/v1/rpc/send_order", Some(&body)).map(drop)
    }

    /// Everything this device has to do that is not over.
    pub fn take_orders(&self, device: &str) -> Result<Vec<Task>> {
        read(self.call("/rest/v1/rpc/take_orders", Some(&json!({"device": device})))?)
    }

    pub fn finish_order(&self, id: &str, done: bool) -> Result<()> {
        let body = json!({"id": id, "done": done});
        self.call("/rest/v1/rpc/finish_order", Some(&body))
            .map(drop)
    }

    /// What all devices were asked for, latest first.
    pub fn orders(&self) -> Result<Vec<Sent>> {
        read(self.call(
            "/rest/v1/orders?select=device,title,state&order=made_at.desc&limit=100",
            None,
        )?)
    }

    pub fn go_back(&self, day: &str) -> Result<()> {
        let body = json!({"day": day});
        self.call("/rest/v1/rpc/go_back", Some(&body)).map(drop)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{channel, Receiver};

    use super::*;

    /// Gives these answers one after the other and tells what was asked.
    pub(crate) fn server(answers: Vec<(u16, Value)>) -> (String, Receiver<(String, Value)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (asked, questions) = channel();
        std::thread::spawn(move || {
            for (status, answer) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut head, mut length) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let lower = line.to_lowercase();
                    if let Some(size) = lower.strip_prefix("content-length:") {
                        length = size.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                    head += &line;
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body = serde_json::from_slice(&body).unwrap_or_default();
                asked.send((head, body)).unwrap();
                let answer = answer.to_string();
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                )
                .unwrap();
            }
        });
        (address, questions)
    }

    pub(crate) fn session(access: &str, refresh: &str) -> Value {
        json!({
            "access_token": access, "refresh_token": refresh, "expires_in": 3600,
            "user": {"id": "u1", "email": "a@example.invalid",
                "app_metadata": {"provider": "email"}, "user_metadata": {"full_name": "Ada"}},
        })
    }

    #[test]
    fn reports_without_saying_who() {
        let (address, asked) = server(vec![(204, Value::Null)]);
        let report = Report {
            app: "1.0.0",
            source: "youtube",
            account: false,
            fresh: true,
            gap: None,
            features: [("desk".to_string(), Some(2))].into(),
        };
        send_to(&address, "report", &report).unwrap();
        let (head, body) = asked.recv().unwrap();
        assert!(head.starts_with("POST /rest/v1/rpc/report "));
        assert!(!head.to_lowercase().contains("authorization"));
        let expected = json!({"system": system(), "app": "1.0.0", "source": "youtube",
            "account": false, "fresh": true, "gap": null, "features": {"desk": 2}});
        assert_eq!(body, expected);
    }

    #[test]
    fn signs_in_with_a_password_and_renews_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account.json");
        let (address, asked) = server(vec![
            (400, json!({"msg": "Invalid login credentials"})),
            (200, session("one", "r1")),
            (401, json!({"message": "JWT expired"})),
            (200, session("two", "r2")),
            (200, json!([{"name": "settings", "version": 3}])),
            (200, json!(null)),
        ]);
        let cloud = Cloud::at(path.clone(), &address);
        assert_eq!(cloud.user(), None);
        assert!(cloud.enter_password("a@example.invalid", "x").is_err());
        assert_eq!(cloud.user(), None);
        let user = cloud.enter_password("a@example.invalid", "123456");
        let user = user.unwrap();
        assert!(user.password);
        assert_eq!((user.name.as_str(), user.id.as_str()), ("Ada", "u1"));
        assert_eq!(cloud.look("dev", "1").unwrap()["settings"], 3);
        assert_eq!(cloud.keep("settings", &json!({}), 2).unwrap(), None);

        let asked: Vec<_> = asked.iter().collect();
        assert_eq!(asked[1].1["password"], "123456");
        assert_eq!(asked[3].1["refresh_token"], "r1");
        assert!(asked[4].0.to_lowercase().contains("bearer two"));
        // It is still there after a restart.
        assert_eq!(Cloud::at(path, &address).user(), Some(user));
    }

    #[test]
    fn forgets_an_account_that_is_gone_but_not_without_a_connection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account.json");
        let mut old = Session::read(&session("old", "r")).unwrap();
        old.expires_at = 0;
        Secret::new(path.clone()).save(&old).unwrap();
        let cloud = Cloud::at(path.clone(), "http://127.0.0.1:1");
        assert!(cloud.look("dev", "1").is_err());
        assert!(cloud.user().is_some() && path.exists());

        let gone = json!({"error_description": "Invalid Refresh Token"});
        let (address, _asked) = server(vec![(400, gone)]);
        let cloud = Cloud::at(path.clone(), &address);
        assert!(matches!(cloud.look("dev", "1"), Err(Error::SignIn(_))));
        assert!(cloud.user().is_none() && !path.exists());
    }

    #[test]
    fn shows_only_ways_that_work() {
        let dir = tempfile::tempdir().unwrap();
        let on = |free: bool| {
            json!({"external": {"github": true, "google": false, "email": true},
                "mailer_autoconfirm": free})
        };
        let (address, _asked) = server(vec![(200, on(true)), (200, on(false))]);
        let cloud = Cloud::at(dir.path().join("x"), &address);
        let ways = cloud.ways().unwrap();
        assert_eq!((ways.providers, ways.password), (vec![1], true));
        assert!(!cloud.ways().unwrap().password);
    }

    #[test]
    fn gets_back_in_with_the_recovery_code() {
        let dir = tempfile::tempdir().unwrap();
        let (address, asked) = server(vec![
            (204, json!(null)),
            (200, session("one", "r1")),
            (200, json!("AAAAA-BBBBB")),
        ]);
        let cloud = Cloud::at(dir.path().join("x"), &address);
        cloud.recover("a@example.invalid", "C", "new").unwrap();
        assert_eq!(cloud.new_recovery_code().unwrap(), "AAAAA-BBBBB");
        let asked: Vec<_> = asked.iter().collect();
        assert_eq!(asked[0].1["code"], "C");
        assert_eq!(asked[1].1["password"], "new");
    }
}
