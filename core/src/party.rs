//! Guests vote on what plays next, in the browser of their phone.
//!
//! The page is a part of the website (`docs/vote.html`). It and the app reach
//! each other over two open channels of Supabase Realtime, from any network:
//! guests speak on one that only the app hears, and the app answers on the
//! other. Their names have a part nobody can guess, so that only those who see
//! the code get in. A guest is known by a number their browser made up.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::realtime::{Channel, Heard};

/// The part after it never reaches the server of the website.
const PAGE: &str = "https://spotiplayer.pages.dev/vote#";
const MOST_GUESTS: usize = 200;
/// How many songs guests see and vote on.
pub const COMING: usize = 20;
/// How many songs of one guest may wait.
const MOST_WAITING: usize = 3;
/// How long a search may wait for its turn.
const PATIENCE: Duration = Duration::from_secs(5);
/// Spotify is asked no more often than this, whoever searches.
const SEARCH_PAUSE: Duration = Duration::from_millis(1000);
const MOST_FOUND: usize = 12;
/// Searches at the same time.
const MOST_AT_ONCE: usize = 8;
/// Answers of earlier searches that are kept.
const MOST_SEARCHES: usize = 50;
/// Who has said nothing for so long has left. The page speaks every 25 s.
const GONE: Duration = Duration::from_secs(60);
/// Guests hear of changes together, not of each alone.
const GATHER: Duration = Duration::from_millis(300);
/// And that the app is still there.
const STILL: Duration = Duration::from_secs(20);
/// The song has moved if it is so far from where it should be.
const JUMP_MS: u32 = 1500;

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
    /// Whether guests can reach it.
    Connected(bool),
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
    guests: HashMap<String, Guest>,
    /// Who told of how many.
    told: usize,
    votes: HashMap<String, HashSet<String>>,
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
    fn guest(&mut self, who: &str) -> Option<&mut Guest> {
        if self.guests.len() >= MOST_GUESTS && !self.guests.contains_key(who) {
            return None;
        }
        Some(self.guests.entry(who.to_string()).or_default())
    }

    /// The page always tells of all its votes, so that none can get lost.
    /// Returns whether that changed something.
    fn vote(&mut self, who: &str, wanted: &[String]) -> bool {
        let mut changed = false;
        for (uri, votes) in &mut self.votes {
            changed |= !wanted.contains(uri) && votes.remove(who);
        }
        for uri in wanted.iter().take(COMING + MOST_WAITING) {
            if self.is_coming(uri) {
                changed |= self.vote_for(who, uri);
            }
        }
        self.votes.retain(|_, votes| !votes.is_empty());
        changed
    }

    fn vote_for(&mut self, who: &str, uri: &str) -> bool {
        let votes = self.votes.entry(uri.to_string()).or_default();
        votes.insert(who.to_string())
    }

    /// Returns the song if it has to be put into the queue.
    fn suggest(&mut self, who: &str, uri: &str) -> Result<Option<Song>, &'static str> {
        if self.is_coming(uri) {
            self.vote_for(who, uri);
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
        self.vote_for(who, uri);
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

    fn position(&self) -> u32 {
        let passed = match (self.stage.playing, self.since) {
            (true, Some(since)) => since.elapsed().as_millis() as u32,
            _ => 0,
        };
        self.stage.position_ms.saturating_add(passed)
    }

    fn seen(&self) -> Seen<'_> {
        let of = |song| SeenSong {
            song,
            votes: self.count(&song.uri),
            from: self
                .guests
                .values()
                .find(|guest| guest.waiting.contains(&song.uri))
                .map_or("", |guest| &guest.name),
        };
        Seen {
            host: &self.host,
            now: self.stage.now.as_ref(),
            playing: self.stage.playing,
            position: self.position(),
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
    work: Sender<Work>,
    key: String,
}

struct Shared {
    room: Mutex<Room>,
    search: Search,
    event: OnPartyEvent,
}

enum Work {
    Heard(Heard),
    /// Guests have to see something new.
    Changed,
    /// Also if it is the same as before.
    Again,
    /// For the one who asked with this number.
    Found(String, Vec<Song>),
    Over,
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
    pub fn start(host: &str, search: Search, event: OnPartyEvent) -> Self {
        let key = format!("{:024x}", rand::random::<u128>() >> 32);
        let (work, jobs) = channel();
        let hears = work.clone();
        let ears = Channel::open(&format!("votes:{key}"), move |heard| {
            let _ = hears.send(Work::Heard(heard));
        });
        let ready = work.clone();
        let mouth = Channel::open(&format!("party:{key}"), move |heard| {
            // Nobody heard what was said before.
            if heard == Heard::Joined {
                let _ = ready.send(Work::Again);
            }
        });
        let party = Self::with(key, host, search, event, work);
        let (shared, work) = (party.shared.clone(), party.work.clone());
        std::thread::spawn(move || {
            run(&shared, &work, &jobs, |what| mouth.say(what));
            // Until then it had to hear.
            drop(ears);
        });
        party
    }

    fn with(
        key: String,
        host: &str,
        search: Search,
        event: OnPartyEvent,
        work: Sender<Work>,
    ) -> Self {
        let room = Room {
            host: host.to_string(),
            may_suggest: true,
            ..Default::default()
        };
        let shared = Arc::new(Shared {
            room: Mutex::new(room),
            search,
            event,
        });
        Self { shared, work, key }
    }

    /// What guests open.
    pub fn link(&self) -> String {
        format!("{PAGE}{}", self.key)
    }

    pub fn show(&self, stage: Stage) {
        self.shared.room().show(stage);
        let _ = self.work.send(Work::Changed);
    }

    pub fn let_suggest(&self, on: bool) {
        self.shared.room().may_suggest = on;
        let _ = self.work.send(Work::Changed);
    }

    /// Puts what comes next in the order guests want: the songs, and how many
    /// of them play before the list goes on. `None` if it already is.
    pub fn order(&self, next: &[String], queued: usize) -> Option<(Vec<String>, usize)> {
        self.shared.room().order(next, queued)
    }
}

impl Drop for Party {
    fn drop(&mut self) {
        let _ = self.work.send(Work::Over);
    }
}

/// What guests were told last.
#[derive(Default)]
struct Told {
    room: Value,
    position: u32,
    playing: bool,
    at: Option<Instant>,
}

impl Told {
    /// What to say if something is new, or `anyway`.
    fn renew(&mut self, room: &Room, anyway: bool) -> Option<Value> {
        let mut new = json!(room.seen());
        let position = room.position();
        // It moves by itself.
        new["position"] = Value::Null;
        let passed = match (self.playing, self.at) {
            (true, Some(at)) => at.elapsed().as_millis() as u32,
            _ => 0,
        };
        let moved = position.abs_diff(self.position.saturating_add(passed)) > JUMP_MS;
        let quiet = self.at.is_some_and(|at| at.elapsed() < STILL);
        if !anyway && !moved && quiet && new == self.room {
            return None;
        }
        self.room = new.clone();
        self.position = position;
        self.playing = room.stage.playing;
        self.at = Some(Instant::now());
        new["position"] = position.into();
        Some(json!({ "room": new }))
    }
}

fn run(shared: &Arc<Shared>, work: &Sender<Work>, jobs: &Receiver<Work>, say: impl Fn(Value)) {
    let mut told = Told::default();
    let searches = Arc::new(());
    // When guests hear of what is new, and whether somebody waits for it.
    let mut due: Option<Instant> = None;
    let mut anyway = false;
    loop {
        let wait = due.map_or(STILL, |due| due.saturating_duration_since(Instant::now()));
        let job = jobs.recv_timeout(wait);
        let mut soon = || {
            due.get_or_insert_with(|| Instant::now() + GATHER);
        };
        match job {
            Err(RecvTimeoutError::Timeout) => {
                due = None;
                shared.tell_guests();
                if let Some(room) = told.renew(&shared.room(), anyway) {
                    say(room);
                }
                anyway = false;
            }
            Ok(Work::Changed) => soon(),
            Ok(Work::Again) => {
                anyway = true;
                soon();
            }
            Ok(Work::Found(ask, songs)) => say(json!({ "ask": ask, "found": songs })),
            Ok(Work::Heard(Heard::Joined)) => (shared.event)(PartyEvent::Connected(true)),
            Ok(Work::Heard(Heard::Lost)) => (shared.event)(PartyEvent::Connected(false)),
            Ok(Work::Heard(Heard::Said(said))) => {
                let Ok(said) = serde_json::from_value::<Said>(said) else {
                    continue;
                };
                match follow(shared, &said) {
                    Answer::Nothing => {}
                    Answer::Room => {
                        anyway = true;
                        soon();
                    }
                    Answer::Problem(why) => say(json!({ "ask": said.ask, "problem": why })),
                    Answer::Search if Arc::strong_count(&searches) > MOST_AT_ONCE => {}
                    Answer::Search => {
                        let (shared, work) = (shared.clone(), work.clone());
                        let one = searches.clone();
                        std::thread::spawn(move || {
                            let songs = search(&shared, &said.words).unwrap_or_default();
                            let _ = work.send(Work::Found(said.ask, songs));
                            drop(one);
                        });
                    }
                }
            }
            Ok(Work::Over) | Err(RecvTimeoutError::Disconnected) => {
                say(json!({ "over": true }));
                return;
            }
        }
    }
}

/// What the page says. Everybody with the link can make up all of it.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Said {
    who: String,
    name: String,
    /// Has not seen anything yet.
    new: bool,
    votes: Option<Vec<String>>,
    /// The address of a song.
    suggest: String,
    words: String,
    /// By this the page knows the answer again.
    ask: String,
}

enum Answer {
    Nothing,
    /// All see the room again.
    Room,
    Problem(&'static str),
    Search,
}

fn follow(shared: &Shared, said: &Said) -> Answer {
    let plain = |text: &str| text.len() <= 40 && text.bytes().all(|b| b.is_ascii_alphanumeric());
    if said.who.len() < 16 || !plain(&said.who) || !plain(&said.ask) {
        return Answer::Nothing;
    }
    let mut room = shared.room();
    let Some(guest) = room.guest(&said.who) else {
        return Answer::Problem("Too many guests");
    };
    guest.seen = Some(Instant::now());
    let name = tidy(&said.name);
    if !name.is_empty() {
        guest.name = name;
    }
    let name = guest.name.clone();
    if !said.words.is_empty() {
        return Answer::Search;
    }
    let votes = said.votes.as_ref();
    let voted = votes.is_some_and(|votes| room.vote(&said.who, votes));
    let suggested = match said.suggest.as_str() {
        "" => None,
        uri => Some(room.suggest(&said.who, uri)),
    };
    drop(room);
    shared.tell_guests();
    match suggested {
        Some(Err(why)) => return Answer::Problem(why),
        Some(Ok(Some(song))) => (shared.event)(PartyEvent::Suggested(song, name)),
        Some(Ok(None)) => (shared.event)(PartyEvent::Voted),
        None if voted => (shared.event)(PartyEvent::Voted),
        None if said.new => {}
        None => return Answer::Nothing,
    }
    Answer::Room
}

/// As it is shown to others.
fn tidy(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(24).collect();
    name.trim().to_string()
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

    fn votes(room: &mut Room, who: &str, uris: &[&str]) -> bool {
        let uris: Vec<String> = uris.iter().map(ToString::to_string).collect();
        room.vote(who, &uris)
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
        assert!(votes(&mut room, "1", &["c"]) && !votes(&mut room, "1", &["c"]));
        assert!(votes(&mut room, "1", &["c", "d"]) && votes(&mut room, "2", &["d"]));
        assert!(!votes(&mut room, "1", &["c", "d", "unknown"]));
        let (order, queued) = room.order(&next, 1).unwrap();
        assert_eq!((order.concat().as_str(), queued), ("dcab", 3));
        assert_eq!(room.order(&order, queued), None, "it is as it should be");
        assert!(votes(&mut room, "1", &["d"]));
        assert_eq!((room.count("c"), room.count("d")), (0, 2));
    }

    #[test]
    fn votes_end_when_the_song_plays() {
        let mut room = room(&["a", "b"]);
        votes(&mut room, "1", &["a"]);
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
        assert!(room.suggest("1", "x").is_err(), "nobody found it");
        let found = ["x", "y", "z", "q", "a"].map(song).to_vec();
        room.found.push_front(("words".into(), found));
        assert_eq!(room.suggest("1", "x"), Ok(Some(song("x"))));
        assert_eq!(room.count("x"), 1);
        assert_eq!(room.suggest("2", "x"), Ok(None), "a vote for it");
        assert_eq!(room.count("x"), 2);
        assert_eq!(room.suggest("1", "a"), Ok(None), "it comes already");
        assert!(room.suggest("1", "y").is_ok() && room.suggest("1", "z").is_ok());
        assert!(room.suggest("1", "q").is_err());
        room.show(Stage {
            now: Some(song("x")),
            ..Default::default()
        });
        assert!(room.suggest("1", "q").is_ok(), "one of them has played");
        room.may_suggest = false;
        assert!(room.suggest("3", "x").is_err());
    }

    /// Works without a connection.
    #[test]
    fn answers_guests() {
        let events: Arc<Mutex<Vec<PartyEvent>>> = Arc::default();
        let kept = events.clone();
        let search: Search = Arc::new(|words| Some(vec![song(&format!("found {words}"))]));
        let event: OnPartyEvent = Arc::new(move |event| kept.lock().unwrap().push(event));
        let (work, jobs) = channel();
        let party = Party::with("key".into(), "Mara", search, event, work.clone());
        assert!(party.link().ends_with("/vote#key"));
        party.show(Stage {
            now: Some(song("now")),
            next: vec![song("a"), song("b")],
            ..Default::default()
        });
        let (told, hears) = channel();
        let (shared, own) = (party.shared.clone(), work.clone());
        let thread = std::thread::spawn(move || {
            run(&shared, &own, &jobs, |what| told.send(what).unwrap());
        });
        let say = |what: Value| {
            let mut said = json!({ "who": "0123456789abcdef" });
            let fields = said.as_object_mut().unwrap();
            fields.extend(what.as_object().unwrap().clone());
            work.send(Work::Heard(Heard::Said(said))).unwrap();
        };
        let next = || hears.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(next()["room"]["host"], "Mara");
        say(json!({"who": "short", "votes": ["b"]}));
        say(json!({"name": " Ben\n ", "new": true}));
        assert_eq!(next()["room"]["next"][1]["votes"], 0);
        say(json!({"votes": ["b"]}));
        assert_eq!(next()["room"]["next"][1]["votes"], 1);
        say(json!({"words": " Some  Song ", "ask": "7"}));
        let found = next();
        assert_eq!(found["ask"], "7");
        assert_eq!(found["found"][0]["uri"], "found some song");
        say(json!({"suggest": "never found", "ask": "8"}));
        assert_eq!(next()["problem"], "Not possible");
        say(json!({"suggest": "found some song", "ask": "9"}));
        assert!(next()["room"].is_object());
        assert_eq!(
            *events.lock().unwrap(),
            [
                PartyEvent::Guests(1),
                PartyEvent::Voted,
                PartyEvent::Suggested(song("found some song"), "Ben".into()),
            ]
        );
        drop(party);
        assert_eq!(next()["over"], true);
        thread.join().unwrap();
    }

    #[test]
    fn says_only_what_is_new() {
        let mut room = room(&["a"]);
        let mut told = Told::default();
        assert!(told.renew(&room, false).is_some());
        assert!(told.renew(&room, false).is_none());
        assert!(told.renew(&room, true).is_some());
        votes(&mut room, "1", &["a"]);
        assert!(told.renew(&room, false).is_some());
        room.stage.position_ms = 60_000;
        assert!(told.renew(&room, false).is_some(), "somebody moved it");
    }
}
