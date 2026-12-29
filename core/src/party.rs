//! Guests vote on what plays next, in the browser of their phone.
//!
//! The app itself hands out the page, to the local network and only while
//! somebody lets guests vote. Its address has a part nobody can guess, so
//! that only those who see the code get in. A guest is known by the address
//! of their device, which leaves everyone one vote for each song.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The same each time, so that a firewall has to be asked only once.
const PORT: u16 = 47_832;
const MOST_GUESTS: usize = 200;
/// Requests at the same time.
const MOST_AT_ONCE: usize = 32;
/// How many songs guests see and vote on.
pub const COMING: usize = 20;
/// How many songs of one guest may wait.
const MOST_WAITING: usize = 3;
const PATIENCE: Duration = Duration::from_secs(5);
/// How often the server looks whether it is still needed.
const LOOK: Duration = Duration::from_millis(200);
/// Spotify is asked no more often than this, whoever searches.
const SEARCH_PAUSE: Duration = Duration::from_millis(1000);
const MOST_FOUND: usize = 12;
/// Answers of earlier searches that are kept.
const MOST_SEARCHES: usize = 50;
/// Who has not asked for so long has left.
const GONE: Duration = Duration::from_secs(30);
/// Of the first lines and of what comes after them.
const MOST_HEAD: u64 = 8 * 1024;
const MOST_BODY: usize = 1024;

const PAGE: &str = include_str!("party.html");
const LOGO: &str = include_str!("../../gui/ui/icons/app.svg");
const FONT: &[u8] = include_bytes!("../../docs/fonts/figtree-400.woff2");
const BOLD: &[u8] = include_bytes!("../../docs/fonts/figtree-700.woff2");

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Song {
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub cover: Option<String>,
    #[serde(skip)]
    pub duration_ms: u32,
}

/// What plays and what comes next.
#[derive(Clone, Debug, Default)]
pub struct Stage {
    pub now: Option<Song>,
    pub playing: bool,
    pub position_ms: u32,
    pub duration_ms: u32,
    pub next: Vec<Song>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PartyEvent {
    /// So many guests are there.
    Guests(usize),
    /// The order may be another one now, see [`Party::order`].
    Voted,
    /// A guest, by name, wants a song that is not there yet.
    Suggested(Song, String),
}

/// Finds songs. Blocking; `None` if that did not work.
pub type Search = Arc<dyn Fn(&str) -> Option<Vec<Song>> + Send + Sync>;
pub type OnPartyEvent = Arc<dyn Fn(PartyEvent) + Send + Sync>;

#[derive(Default)]
struct Guest {
    name: String,
    seen: Option<Instant>,
    /// What they suggested and has not played yet.
    waiting: Vec<String>,
}

#[derive(Default)]
struct Room {
    host: String,
    stage: Stage,
    since: Option<Instant>,
    guests: HashMap<IpAddr, Guest>,
    /// Who told of how many.
    told: usize,
    votes: HashMap<String, HashSet<IpAddr>>,
    may_suggest: bool,
    /// The latest searches, and what they found.
    found: VecDeque<(String, Vec<Song>)>,
    searched: Option<Instant>,
}

impl Room {
    fn count(&self, uri: &str) -> usize {
        self.votes.get(uri).map_or(0, HashSet::len)
    }

    /// Whether this is about to play, or somebody wants it to.
    fn is_coming(&self, uri: &str) -> bool {
        self.stage.next.iter().any(|song| song.uri == uri) || self.is_waiting(uri)
    }

    fn is_waiting(&self, uri: &str) -> bool {
        let mut waiting = self.guests.values().flat_map(|guest| &guest.waiting);
        waiting.any(|known| known == uri)
    }

    /// Forgets the votes for what plays now.
    fn show(&mut self, stage: Stage) {
        let uri = |stage: &Stage| stage.now.as_ref().map(|song| song.uri.clone());
        if let Some(now) = uri(&stage).filter(|now| uri(&self.stage).as_ref() != Some(now)) {
            self.votes.remove(&now);
            for guest in self.guests.values_mut() {
                guest.waiting.retain(|waiting| *waiting != now);
            }
        }
        self.stage = stage;
        self.since = Some(Instant::now());
    }

    /// `None` if there are too many already.
    fn guest(&mut self, who: IpAddr) -> Option<&mut Guest> {
        if self.guests.len() >= MOST_GUESTS && !self.guests.contains_key(&who) {
            return None;
        }
        Some(self.guests.entry(who).or_default())
    }

    fn vote(&mut self, who: IpAddr, uri: &str, on: bool) -> bool {
        if !self.is_coming(uri) {
            return false;
        }
        let votes = self.votes.entry(uri.to_string()).or_default();
        match on {
            true => votes.insert(who),
            false => votes.remove(&who),
        }
    }

    /// Returns the song if it has to be put into the queue.
    fn suggest(&mut self, who: IpAddr, uri: &str) -> Result<Option<Song>, &'static str> {
        if self.is_coming(uri) {
            self.vote(who, uri, true);
            return Ok(None);
        }
        // Only what was found, so that nobody makes up songs.
        let known = self.found.iter().flat_map(|(_, songs)| songs);
        let song = known.clone().find(|song| song.uri == uri).cloned();
        let song = song.filter(|_| self.may_suggest).ok_or("Not possible")?;
        let guest = self.guest(who).ok_or("Too many guests")?;
        if guest.waiting.len() >= MOST_WAITING {
            return Err("Wait until one of your songs has played");
        }
        guest.waiting.push(uri.to_string());
        self.vote(who, uri, true);
        Ok(Some(song))
    }

    fn order(&self, next: &[String], queued: usize) -> Option<(Vec<String>, usize)> {
        let among = next.len().min(COMING);
        let mut order: Vec<usize> = (0..among).collect();
        order.sort_by_key(|at| std::cmp::Reverse(self.count(&next[*at])));
        if order.is_sorted() {
            return None;
        }
        let first = |at: &&usize| **at < queued || self.count(&next[**at]) > 0;
        let queued = order.iter().filter(first).count();
        Some((order.iter().map(|at| next[*at].clone()).collect(), queued))
    }

    /// How many are there, if that has changed.
    fn count_guests(&mut self) -> Option<usize> {
        let there = |guest: &&Guest| guest.seen.is_some_and(|seen| seen.elapsed() < GONE);
        let count = self.guests.values().filter(there).count();
        (std::mem::replace(&mut self.told, count) != count).then_some(count)
    }

    fn seen_by(&self, who: IpAddr) -> Seen<'_> {
        let of = |song| SeenSong {
            song,
            votes: self.count(&song.uri),
            mine: self.votes.get(&song.uri).is_some_and(|v| v.contains(&who)),
            from: self
                .guests
                .values()
                .find(|guest| guest.waiting.contains(&song.uri))
                .map_or("", |guest| &guest.name),
        };
        let passed = match (self.stage.playing, self.since) {
            (true, Some(since)) => since.elapsed().as_millis() as u32,
            _ => 0,
        };
        Seen {
            host: &self.host,
            now: self.stage.now.as_ref(),
            playing: self.stage.playing,
            position: self.stage.position_ms.saturating_add(passed),
            duration: self.stage.duration_ms,
            next: self.stage.next.iter().take(COMING).map(of).collect(),
            suggest: self.may_suggest,
        }
    }
}

#[derive(Serialize)]
struct SeenSong<'a> {
    #[serde(flatten)]
    song: &'a Song,
    votes: usize,
    mine: bool,
    from: &'a str,
}

#[derive(Serialize)]
struct Seen<'a> {
    host: &'a str,
    now: Option<&'a Song>,
    playing: bool,
    position: u32,
    duration: u32,
    next: Vec<SeenSong<'a>>,
    suggest: bool,
}

/// Runs until it is dropped.
pub struct Party {
    shared: Arc<Shared>,
    port: u16,
}

struct Shared {
    room: Mutex<Room>,
    key: String,
    over: AtomicBool,
    busy: AtomicUsize,
    search: Search,
    event: OnPartyEvent,
}

impl Shared {
    fn room(&self) -> MutexGuard<'_, Room> {
        self.room.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell_guests(&self) {
        let count = self.room().count_guests();
        if let Some(count) = count {
            (self.event)(PartyEvent::Guests(count));
        }
    }
}

impl Party {
    pub fn start(host: &str, search: Search, event: OnPartyEvent) -> io::Result<Self> {
        let any = Ipv4Addr::UNSPECIFIED;
        let listener = TcpListener::bind((any, PORT)).or_else(|_| TcpListener::bind((any, 0)))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            room: Mutex::new(Room {
                host: host.to_string(),
                may_suggest: true,
                ..Default::default()
            }),
            key: format!("{:016x}", rand::random::<u64>()),
            over: AtomicBool::new(false),
            busy: AtomicUsize::new(0),
            search,
            event,
        });
        let served = shared.clone();
        std::thread::spawn(move || serve(&listener, &served));
        Ok(Self { shared, port })
    }

    /// What guests open, if this device has that address.
    pub fn link(&self, address: Ipv4Addr) -> String {
        format!("http://{address}:{}/{}/", self.port, self.shared.key)
    }

    pub fn show(&self, stage: Stage) {
        self.shared.room().show(stage);
    }

    pub fn let_suggest(&self, on: bool) {
        self.shared.room().may_suggest = on;
    }

    /// Puts what comes next in the order guests want: the songs, and how many
    /// of them play before the list goes on. `None` if it already is.
    pub fn order(&self, next: &[String], queued: usize) -> Option<(Vec<String>, usize)> {
        self.shared.room().order(next, queued)
    }
}

impl Drop for Party {
    fn drop(&mut self) {
        self.shared.over.store(true, Ordering::Relaxed);
    }
}

fn serve(listener: &TcpListener, shared: &Arc<Shared>) {
    while !shared.over.load(Ordering::Relaxed) {
        let Ok((stream, from)) = listener.accept() else {
            std::thread::sleep(LOOK);
            shared.tell_guests();
            continue;
        };
        if shared.busy.load(Ordering::Relaxed) >= MOST_AT_ONCE {
            continue;
        }
        shared.busy.fetch_add(1, Ordering::Relaxed);
        let shared = shared.clone();
        std::thread::spawn(move || {
            if let Err(e) = answer(stream, from.ip(), &shared) {
                log::debug!("a guest got no answer: {e}");
            }
            shared.busy.fetch_sub(1, Ordering::Relaxed);
        });
    }
}

struct Request {
    post: bool,
    path: String,
    body: Vec<u8>,
    /// Only the page itself can say so, no other page the guest has open.
    own: bool,
}

fn read(stream: &TcpStream) -> io::Result<Request> {
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    let mut reader = BufReader::new(stream).take(MOST_HEAD);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut words = line.split(' ');
    let post = match words.next() {
        Some("GET") => false,
        Some("POST") => true,
        _ => return Err(bad()),
    };
    let path = words.next().ok_or_else(bad)?.to_string();
    let (mut length, mut own) = (0, false);
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(bad());
        }
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().map_err(|_| bad())?,
            "x-guest" => own = true,
            _ => {}
        }
    }
    if length > MOST_BODY {
        return Err(bad());
    }
    let mut body = vec![0; length];
    reader.set_limit(MOST_BODY as u64);
    reader.read_exact(&mut body)?;
    Ok(Request {
        post,
        path,
        body,
        own,
    })
}

const HTML: &str = "text/html; charset=utf-8";
const JSON: &str = "application/json";

fn write(mut stream: &TcpStream, status: &str, kind: &str, body: &[u8]) -> io::Result<()> {
    let keep = match kind {
        HTML | JSON => "no-store",
        _ => "max-age=86400",
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Cache-Control: {keep}\r\nConnection: close\r\nReferrer-Policy: no-referrer\r\n\
         X-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'self'; \
         script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' https:; \
         frame-ancestors 'none'\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)
}

/// What the page sends: one of these, or all.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Said {
    name: String,
    uri: String,
    on: bool,
    words: String,
}

/// As it is shown to others.
fn tidy(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(24).collect();
    name.trim().to_string()
}

fn answer(stream: TcpStream, who: IpAddr, shared: &Shared) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    let request = read(&stream)?;
    let inside = request.path.strip_prefix('/').and_then(|path| {
        let path = path.strip_prefix(shared.key.as_str())?;
        path.strip_prefix('/')
    });
    let nothing = || write(&stream, "404 Not Found", "text/plain", b"");
    let Some(what) = inside.filter(|_| !shared.over.load(Ordering::Relaxed)) else {
        return nothing();
    };
    if !request.post {
        return match what {
            "" => write(&stream, "200 OK", HTML, PAGE.as_bytes()),
            "logo.svg" => write(&stream, "200 OK", "image/svg+xml", LOGO.as_bytes()),
            "400.woff2" => write(&stream, "200 OK", "font/woff2", FONT),
            "700.woff2" => write(&stream, "200 OK", "font/woff2", BOLD),
            _ => nothing(),
        };
    }
    let said: Said = serde_json::from_slice(&request.body)?;
    if !request.own {
        return write(&stream, "403 Forbidden", "text/plain", b"");
    }
    let mut problem = "";
    match what {
        "look" => {
            if let Some(guest) = shared.room().guest(who) {
                guest.seen = Some(Instant::now());
                let name = tidy(&said.name);
                if !name.is_empty() {
                    guest.name = name;
                }
            }
            shared.tell_guests();
        }
        "vote" => {
            let changed = shared.room().vote(who, &said.uri, said.on);
            if changed {
                (shared.event)(PartyEvent::Voted);
            }
        }
        "suggest" => {
            let (song, name) = {
                let mut room = shared.room();
                let song = room.suggest(who, &said.uri);
                let name = room.guests.get(&who).map(|guest| guest.name.clone());
                (song, name.unwrap_or_default())
            };
            match song {
                Ok(Some(song)) => (shared.event)(PartyEvent::Suggested(song, name)),
                Ok(None) => (shared.event)(PartyEvent::Voted),
                Err(why) => problem = why,
            }
        }
        "search" => {
            let found = search(shared, &said.words).unwrap_or_default();
            return write(&stream, "200 OK", JSON, &serde_json::to_vec(&found)?);
        }
        _ => return nothing(),
    }
    let body = {
        let room = shared.room();
        serde_json::json!({ "room": room.seen_by(who), "problem": problem }).to_string()
    };
    write(&stream, "200 OK", JSON, body.as_bytes())
}

fn search(shared: &Shared, words: &str) -> Option<Vec<Song>> {
    let words = tidy_words(words)?;
    let wait = {
        let mut room = shared.room();
        if !room.may_suggest {
            return None;
        }
        if let Some((_, songs)) = room.found.iter().find(|(known, _)| *known == words) {
            return Some(songs.clone());
        }
        // Each gets the next free moment.
        let now = Instant::now();
        let free = room.searched.map_or(now, |last| last + SEARCH_PAUSE);
        let mine = free.max(now);
        if mine - now > PATIENCE {
            return None;
        }
        room.searched = Some(mine);
        mine - now
    };
    std::thread::sleep(wait);
    let mut songs = (shared.search)(&words)?;
    songs.truncate(MOST_FOUND);
    let mut room = shared.room();
    room.found.push_front((words, songs.clone()));
    room.found.truncate(MOST_SEARCHES);
    Some(songs)
}

/// The same for the same search, however it was typed.
fn tidy_words(words: &str) -> Option<String> {
    let words = words.to_lowercase();
    let words: Vec<_> = words.split_whitespace().collect();
    let words: String = words.join(" ").chars().take(80).collect();
    (words.chars().count() > 1).then_some(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(id: &str) -> Song {
        Song {
            uri: id.into(),
            title: id.to_uppercase(),
            ..Default::default()
        }
    }

    fn who(last: u8) -> IpAddr {
        Ipv4Addr::new(10, 0, 0, last).into()
    }

    fn room(next: &[&str]) -> Room {
        let mut room = Room {
            may_suggest: true,
            ..Default::default()
        };
        room.show(Stage {
            now: Some(song("now")),
            next: next.iter().map(|id| song(id)).collect(),
            ..Default::default()
        });
        room
    }

    #[test]
    fn most_votes_play_first() {
        let mut room = room(&["a", "b", "c", "d"]);
        let next = ["a", "b", "c", "d"].map(String::from);
        assert_eq!(room.order(&next, 1), None);
        assert!(room.vote(who(1), "c", true) && !room.vote(who(1), "c", true));
        assert!(room.vote(who(1), "d", true) && room.vote(who(2), "d", true));
        assert!(!room.vote(who(1), "unknown", true));
        let (order, queued) = room.order(&next, 1).unwrap();
        assert_eq!((order.concat().as_str(), queued), ("dcab", 3));
        assert_eq!(room.order(&order, queued), None, "it is as it should be");
        assert!(room.vote(who(1), "c", false));
        assert_eq!((room.count("c"), room.count("d")), (0, 2));
    }

    #[test]
    fn votes_end_when_the_song_plays() {
        let mut room = room(&["a", "b"]);
        room.vote(who(1), "a", true);
        room.show(Stage {
            now: Some(song("a")),
            next: vec![song("b"), song("a")],
            ..Default::default()
        });
        assert_eq!(room.count("a"), 0);
    }

    #[test]
    fn suggests_what_was_found_and_not_too_much() {
        let mut room = room(&["a"]);
        assert!(room.suggest(who(1), "x").is_err(), "nobody found it");
        let found = ["x", "y", "z", "q", "a"].map(song).to_vec();
        room.found.push_front(("words".into(), found));
        assert_eq!(room.suggest(who(1), "x"), Ok(Some(song("x"))));
        assert_eq!(room.count("x"), 1);
        assert_eq!(room.suggest(who(2), "x"), Ok(None), "a vote for it");
        assert_eq!(room.count("x"), 2);
        assert_eq!(room.suggest(who(1), "a"), Ok(None), "it comes already");
        assert!(room.suggest(who(1), "y").is_ok() && room.suggest(who(1), "z").is_ok());
        assert!(room.suggest(who(1), "q").is_err());
        room.show(Stage {
            now: Some(song("x")),
            ..Default::default()
        });
        assert!(room.suggest(who(1), "q").is_ok(), "one of them has played");
        room.may_suggest = false;
        assert!(room.suggest(who(3), "x").is_err());
    }

    fn ask(port: u16, text: String) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream.write_all(text.as_bytes()).unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        String::from_utf8_lossy(&answer).into_owned()
    }

    #[test]
    fn answers_guests_and_nobody_else() {
        let events: Arc<Mutex<Vec<PartyEvent>>> = Arc::default();
        let kept = events.clone();
        let search: Search = Arc::new(|words| Some(vec![song(&format!("found {words}"))]));
        let party = Party::start(
            "Mara",
            search,
            Arc::new(move |event| kept.lock().unwrap().push(event)),
        )
        .unwrap();
        party.show(Stage {
            now: Some(song("now")),
            next: vec![song("a"), song("b")],
            ..Default::default()
        });
        let link = party.link(Ipv4Addr::LOCALHOST);
        let key = link.rsplit('/').nth(1).unwrap().to_string();
        let get = |path: &str| ask(party.port, format!("GET {path} HTTP/1.1\r\n\r\n"));
        assert!(get("/").starts_with("HTTP/1.1 404"));
        assert!(get("/0000000000000000/").starts_with("HTTP/1.1 404"));
        assert!(get(&format!("/{key}/")).contains("<!DOCTYPE html>"));
        let post = |what: &str, own: &str, body: &str| {
            let length = body.len();
            ask(
                party.port,
                format!(
                    "POST /{key}/{what} HTTP/1.1\r\n{own}Content-Length: {length}\r\n\r\n{body}"
                ),
            )
        };
        const OWN: &str = "X-Guest: 1\r\n";
        assert!(post("vote", "", r#"{"uri":"b","on":true}"#).starts_with("HTTP/1.1 403"));
        let seen = post("look", OWN, r#"{"name":" Ben\n "}"#);
        assert!(seen.contains(r#""host":"Mara""#), "{seen}");
        let voted = post("vote", OWN, r#"{"uri":"b","on":true}"#);
        assert!(
            voted.contains(r#""votes":1"#) && voted.contains(r#""mine":true"#),
            "{voted}"
        );
        let found = post("search", OWN, r#"{"words":" Some  Song "}"#);
        assert!(found.contains("found some song"), "{found}");
        post("suggest", OWN, r#"{"uri":"found some song"}"#);
        assert_eq!(
            *events.lock().unwrap(),
            [
                PartyEvent::Guests(1),
                PartyEvent::Voted,
                PartyEvent::Suggested(song("found some song"), "Ben".into()),
            ]
        );
    }
}
