//! Notes: a line and a song that friends see for a day. Friends are who the
//! user follows at Spotify and who follows back; `supabase/` decides that.
//! UI thread only.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString};
use spotiplayer_core::browse::{Entry, Kind};
use spotiplayer_core::cloud::Cloud as Server;
use spotiplayer_core::notes::{self as core, can_share, Answer, Draft, Note, CLIP_MS};
use spotiplayer_core::people::{profile_of, user_name};
use spotiplayer_core::{CancellationToken, Details, Error, Job, Result};
use spotiplayer_player::Item;

use crate::account::{load, now, save};
use crate::covers::{self, EntryModel, Row};
use crate::source::Source;
use crate::worker::duration;
use crate::{
    account, boards, clip, cloud, demo, look, menu, pages, people, platform, playback, recap,
    social, App, Bubble, Client, Cloud, Controller, Feel, NotePage, Notes,
};

/// Mentions the user was told about.
const FILE: &str = "notes-seen.json";
const GLANCE: Duration = Duration::from_secs(60);
/// How often to look for notes, in seconds.
const EVERY: i64 = 5 * 60;
/// And when the menu with them opens.
const FRESH: i64 = 30;
/// Whom the user follows changes less often.
const FOLLOWED: i64 = 30 * 60;
/// Friends to choose from for a mention.
const SHOWN: usize = 100;
/// While the user types.
const SEARCH_DELAY: Duration = Duration::from_millis(350);
/// Songs to choose from.
const MOST_FOUND: usize = 30;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Song {
    pub entry: Entry,
    pub duration_ms: u32,
}

#[derive(Default)]
struct State {
    /// As the server knows the user, if it does.
    me: Option<String>,
    notes: Vec<Note>,
    answers: Vec<Answer>,
    /// Whom the user follows, and when that was asked.
    friends: Vec<Entry>,
    friends_at: i64,
    /// Others who write to the user or are written to, by their name.
    others: HashMap<String, Entry>,
    songs: HashMap<String, Song>,
    /// When the server was asked last.
    asked_at: i64,
    asking: bool,
    /// Counts sign-ins and changes, so that late answers are left out.
    round: u64,
    /// The note that is open.
    open: String,
    song: Option<Song>,
    start_ms: u32,
    tags: Vec<String>,
    /// Those the user can choose from.
    found: Vec<Song>,
    /// What plays and follows, for before the user searches.
    near: Vec<Song>,
    /// The chosen song is for the day, not for a note.
    for_day: bool,
    /// Counts searches, so that late answers are left out.
    search: u64,
    typing: slint::Timer,
    cancel: CancellationToken,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static FRIENDS: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static PERSON: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static SONG: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static DRAFT: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static FOUND: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static ANSWERS: Rc<EntryModel> = EntryModel::new(covers::ROW);
}

fn with<T>(act: impl FnOnce(&mut State) -> T) -> T {
    STATE.with_borrow_mut(act)
}

/// The name of the user at Spotify.
fn own_name() -> String {
    account::read(|library| library.user.clone())
}

/// Somebody of whom only the name of the account is known.
fn nameless(name: &str) -> Entry {
    Entry {
        uri: profile_of(name),
        kind: Kind::Profile,
        title: name.into(),
        ..Default::default()
    }
}

impl State {
    /// Whether the server knows the user as who is signed in here.
    fn is_linked(&self, own: &str) -> bool {
        self.me
            .as_deref()
            .is_some_and(|me| own.is_empty() || me == own)
    }

    fn own(&self) -> Option<&Note> {
        let me = self.me.as_deref()?;
        self.notes
            .iter()
            .find(|note| note.by == me && note.until > now())
    }

    fn by(&self, name: &str) -> Option<&Note> {
        let other = self.me.as_deref() != Some(name);
        let mut notes = self.notes.iter().filter(|_| other);
        notes.find(|note| note.by == name && note.until > now())
    }

    fn friend(&self, name: &str) -> Entry {
        let mut friends = self.friends.iter();
        let known = friends.find(|friend| user_name(&friend.uri) == name);
        let known = known.or_else(|| self.others.get(name));
        known.cloned().unwrap_or_else(|| nameless(name))
    }

    /// Those nobody knows the title of. Each is only returned once, so that
    /// Spotify is not asked again and again for those it does not tell.
    fn unknown(&mut self, names: Vec<String>) -> Vec<String> {
        let mut new = Vec::new();
        for name in names {
            let friend = self.friends.iter().any(|f| user_name(&f.uri) == name);
            if !name.is_empty() && !friend && !self.others.contains_key(&name) {
                self.others.insert(name.clone(), nameless(&name));
                new.push(name);
            }
        }
        new
    }

    fn song_of(&self, note: &Note) -> Option<Song> {
        let uri = note.track.as_ref()?;
        Some(self.songs.get(uri).cloned().unwrap_or_else(|| Song {
            entry: Entry {
                uri: uri.clone(),
                kind: Kind::Track,
                title: "Song".into(),
                ..Default::default()
            },
            duration_ms: 0,
        }))
    }

    fn bubble(&self, note: &Note) -> Bubble {
        let song = self.song_of(note).map(|song| song.entry.title);
        let me = self.me.as_deref().unwrap_or_default();
        Bubble {
            text: note.text.as_str().into(),
            song: song.unwrap_or_default().into(),
            tagged: note.tags.iter().any(|tag| tag == me),
        }
    }

    fn draft(&self, text: &str) -> Draft {
        Draft {
            text: text.trim().into(),
            track: self.song.as_ref().map(|song| song.entry.uri.clone()),
            start_ms: self.song.as_ref().map_or(0, |_| self.start_ms),
            tags: self.tags.clone(),
        }
    }
}

/// Those whom the user follows, once the server knows who the user is.
pub fn friends() -> Option<Vec<Entry>> {
    let own = own_name();
    with(|state| {
        let ready = state.is_linked(&own) && state.friends_at > 0;
        ready.then(|| state.friends.clone())
    })
}

pub fn friend(name: &str) -> Entry {
    with(|state| state.friend(name))
}

pub fn song(uri: &str) -> Option<Song> {
    with(|state| state.songs.get(uri).cloned())
}

pub fn keep_songs(songs: Vec<(String, Song)>) {
    with(|state| state.songs.extend(songs));
}

/// Friends with a note, the latest first.
pub fn authors() -> Vec<Entry> {
    with(|state| {
        let me = state.me.clone().unwrap_or_default();
        let live = state.notes.iter().filter(|n| n.by != me && n.until > now());
        live.map(|note| state.friend(&note.by)).collect()
    })
}

/// What is above the picture of this friend.
pub fn bubble_of(uri: &str) -> Bubble {
    let name = user_name(uri);
    with(|state| state.by(&name).map(|note| state.bubble(note))).unwrap_or_default()
}

pub fn row(entry: Entry, note: String, saved: bool) -> Row {
    Row {
        entry,
        note,
        saved,
        ..Default::default()
    }
}

pub fn song_row(song: Song) -> Row {
    let artist = song.entry.subtitle.clone();
    row(song.entry, artist, false)
}

fn left(seconds: i64) -> String {
    match seconds {
        ..3600 => format!("{} min left", (seconds / 60).max(1)),
        _ => format!("{} h left", (seconds + 1800) / 3600),
    }
}

fn count(answers: usize) -> String {
    match answers {
        1 => "1 answer".into(),
        n => format!("{n} answers"),
    }
}

/// The own note, and those of friends in the menu.
fn show(app: &App) {
    let ui = app.global::<Notes>();
    ui.set_on(app.get_signed_in());
    let name = own_name();
    ui.set_connected(with(|state| state.is_linked(&name)));
    let (own, state) = with(|state| match state.own() {
        Some(note) => {
            let below = match state.answers.len() {
                0 => left(note.until - now()),
                n => count(n),
            };
            (state.bubble(note), below)
        }
        None => (Bubble::default(), "Share one".into()),
    });
    ui.set_own(own);
    ui.set_own_state(state.into());
    people::show_friends_row();
    // What is open may have changed or be over.
    match (ui.get_open(), ui.get_page()) {
        (true, NotePage::Own) => show_own(app),
        (true, NotePage::Friend) => {
            let by = with(|state| {
                let note = state.notes.iter().find(|note| note.id == state.open);
                note.map(|note| note.by.clone())
            });
            if by.is_none_or(|by| !show_friend(app, &by, false)) {
                ui.set_open(false);
            }
        }
        _ => {}
    }
}

fn show_note(app: &App, state: &State, note: &Note) {
    let ui = app.global::<Notes>();
    ui.set_text(note.text.as_str().into());
    let names = note
        .tags
        .iter()
        .map(|tag| match state.me.as_ref() == Some(tag) {
            true => "@you".to_string(),
            false => format!("@{}", state.friend(tag).title),
        });
    ui.set_tags(names.collect::<Vec<_>>().join("  ").into());
    let song = state.song_of(note).map(song_row);
    SONG.with(|model| model.set(song.into_iter().collect()));
}

fn turn(app: &App, page: NotePage) {
    let near = playback::around(MOST_FOUND);
    // While one is chosen, these are those on screen.
    if let Some(near) = near.filter(|_| page != NotePage::Songs) {
        let near = near.iter().filter(|item| can_share(&item.uri)).map(as_song);
        let near = near.collect();
        with(|state| state.near = near);
    }
    let ui = app.global::<Notes>();
    ui.set_page(page);
    ui.set_account(demo::active() || cloud::server().is_some());
    ui.set_problem(SharedString::default());
    ui.set_open(true);
}

fn show_own(app: &App) {
    let answers = with(|state| {
        let note = state.own()?.clone();
        show_note(app, state, &note);
        let time = format!(
            "Shared with friends • {}",
            boards::ago(now() - note.made_at)
        );
        app.global::<Notes>().set_time(time.into());
        let answers = state.answers.iter();
        let answers = answers.map(|a| row(state.friend(&a.by), a.text.clone(), a.heart));
        Some(answers.collect::<Vec<_>>())
    });
    match answers {
        Some(answers) => ANSWERS.with(|model| model.set(answers)),
        None => app.global::<Notes>().set_open(false),
    }
}

/// Returns false if there is no note any more.
fn show_friend(app: &App, name: &str, fresh: bool) -> bool {
    let ui = app.global::<Notes>();
    with(|state| {
        let Some(note) = state.by(name).cloned() else {
            return false;
        };
        let friend = state.friend(name);
        ui.set_name(friend.title.as_str().into());
        ui.set_time(boards::ago(now() - note.made_at).into());
        ui.set_heart(note.heart);
        // What is being typed stays.
        if fresh {
            ui.set_answer(note.answer.as_str().into());
        }
        ui.set_replied(!note.answer.is_empty());
        ui.set_answered(!note.answer.is_empty() && ui.get_answer() == note.answer.as_str());
        show_note(app, state, &note);
        PERSON.with(|model| model.set(vec![row(friend, String::new(), false)]));
        state.open = note.id;
        true
    })
}

/// Opens the note of a friend, if there is one.
pub fn open(app: &App, uri: &str) -> bool {
    let there = show_friend(app, &user_name(uri), true);
    if there {
        turn(app, NotePage::Friend);
        listen(app);
    }
    there
}

fn show_draft(app: &App) {
    let ui = app.global::<Notes>();
    let (friends, song) = with(|state| {
        let people = state.friends.iter().take(SHOWN);
        let friends = people.map(|friend| {
            let tagged = state.tags.contains(&user_name(&friend.uri));
            row(friend.clone(), String::new(), tagged)
        });
        let length = state.song.as_ref().map_or(0, |song| song.duration_ms);
        ui.set_start(duration(state.start_ms).into());
        ui.set_draft_part(CLIP_MS as f32 / length.max(CLIP_MS) as f32);
        ui.set_draft_start(state.start_ms as f32 / length.max(1) as f32);
        (friends.collect(), state.song.clone().map(song_row))
    });
    FRIENDS.with(|model| model.set(friends));
    DRAFT.with(|model| model.set(song.into_iter().collect()));
    let (song, start_ms) = with(|state| (state.song.clone(), state.start_ms));
    playback::with_controller(|c| clip::show(c, app, song.as_ref(), start_ms));
}

/// The song of the note that is open, and where it starts.
fn heard(page: NotePage) -> Option<(Song, u32)> {
    with(|state| {
        let note = match page {
            NotePage::Write => return Some((state.song.clone()?, state.start_ms)),
            NotePage::Own => state.own()?,
            NotePage::Friend => state.notes.iter().find(|note| note.id == state.open)?,
            _ => return None,
        };
        Some((state.song_of(note)?, note.start_ms))
    })
}

/// A note that was just opened is heard at once.
fn listen(app: &App) {
    let Some((song, start_ms)) = heard(app.global::<Notes>().get_page()) else {
        return;
    };
    playback::with_controller(|c| clip::show(c, app, Some(&song), start_ms));
    clip::play(app, &song, start_ms);
}

/// Lets the user choose any song.
fn choose(app: &App, for_day: bool) {
    let ui = app.global::<Notes>();
    ui.set_query(SharedString::default());
    with(|state| {
        state.for_day = for_day;
        state.search += 1;
        state.near = unique(std::mem::take(&mut state.near), latest(), MOST_FOUND);
    });
    show_near(app);
    turn(app, NotePage::Songs);
}

/// What the user listened to last. How long these are is asked for once one is
/// chosen.
fn latest() -> Vec<Song> {
    let diary = recap::own();
    let songs = diary.latest(MOST_FOUND).into_iter();
    let songs = songs.filter(|(uri, song)| can_share(uri) && !song.title.is_empty());
    let songs = songs.map(|(uri, song)| Song {
        entry: Entry {
            uri: uri.clone(),
            kind: Kind::Track,
            title: song.title.clone(),
            subtitle: song.artist.clone(),
            cover_url: song.cover_url.clone(),
            added_at: 0,
        },
        duration_ms: 0,
    });
    songs.collect()
}

/// Each song once, in this order.
fn unique(first: Vec<Song>, more: Vec<Song>, count: usize) -> Vec<Song> {
    let mut seen = BTreeSet::new();
    let songs = first.into_iter().chain(more);
    let songs = songs.filter(|song| seen.insert(song.entry.uri.clone()));
    songs.take(count).collect()
}

fn show_near(app: &App) {
    let near = with(|state| state.near.clone());
    show_found(app, near, "");
}

fn show_found(app: &App, songs: Vec<Song>, note: &str) {
    FOUND.with(|model| model.set(songs.iter().cloned().map(song_row).collect()));
    with(|state| state.found = songs);
    app.global::<Notes>().set_found_note(note.into());
}

fn search(c: &Rc<Controller>, app: &App, text: &str) {
    let text = text.trim().to_string();
    let number = with(|state| {
        state.typing.stop();
        state.search += 1;
        state.search
    });
    if text.is_empty() {
        return show_near(app);
    }
    let worker = c.worker.handle();
    let ask = move || {
        let asked = text.clone();
        worker.ask(
            move |source| async move { source.search(&asked).await },
            move |app, answer| {
                if with(|state| state.search) != number {
                    return;
                }
                let found = match answer {
                    Ok(found) => found.tracks,
                    Err(e) => return show_found(app, Vec::new(), &e),
                };
                let songs = found
                    .into_iter()
                    .map(|(job, details)| to_song(&job, details));
                let songs = songs.filter(|song| can_share(&song.entry.uri));
                let songs: Vec<Song> = songs.take(MOST_FOUND).collect();
                let note = if songs.is_empty() {
                    "Nothing found"
                } else {
                    ""
                };
                show_found(app, songs, note);
            },
        );
    };
    with(|state| {
        let once = slint::TimerMode::SingleShot;
        state.typing.start(once, SEARCH_DELAY, ask);
    });
}

/// Asks how long the chosen song is, so that its part can be moved.
fn measure(c: &Rc<Controller>, uri: &str) {
    let tracks = [uri.to_string()];
    c.worker.ask(
        move |source| async move { Ok(find_songs(&source, &tracks).await) },
        move |app, found| {
            let found = found.ok().and_then(|found| found.into_iter().next());
            let Some((uri, full)) = found else { return };
            let current = with(|state| {
                let mut song = state.song.as_mut().filter(|song| song.entry.uri == uri);
                if let Some(song) = &mut song {
                    song.duration_ms = full.duration_ms;
                }
                song.is_some()
            });
            if current {
                show_draft(app);
            }
        },
    );
}

fn pick(c: &Rc<Controller>, app: &App, uri: &str) {
    let song = with(|state| {
        let mut found = state.found.iter().filter(|_| state.for_day);
        found.find(|song| song.entry.uri == uri).cloned()
    });
    if let Some(song) = song {
        app.global::<Notes>().set_open(false);
        return crate::social::share_day_song(c, app, song);
    }
    let short = with(|state| {
        let mut found = state.found.iter();
        let song = found.find(|song| song.entry.uri == uri).cloned()?;
        let short = song.duration_ms == 0;
        (state.song, state.start_ms) = (Some(song), 0);
        Some(short)
    });
    if short == Some(true) {
        measure(c, uri);
    }
    show_draft(app);
    turn(app, NotePage::Write);
    listen(app);
}

/// Whether the server has said who the user is.
pub fn is_known() -> bool {
    with(|state| state.friends_at > 0)
}

/// Asks to connect the accounts first, if that was not done. Returns whether
/// it was.
pub fn is_connected(app: &App) -> bool {
    let own = own_name();
    let linked = with(|state| state.is_linked(&own));
    if !linked {
        turn(app, NotePage::Connect);
    }
    linked
}

fn write(app: &App) {
    if !is_connected(app) {
        return;
    }
    show_draft(app);
    turn(app, NotePage::Write);
}

fn new_draft(app: &App, song: Option<Song>) {
    with(|state| {
        state.song = song;
        state.start_ms = 0;
        state.tags.clear();
    });
    app.global::<Notes>().set_draft(SharedString::default());
}

pub fn as_song(item: &Item) -> Song {
    Song {
        entry: playback::as_entry(item),
        duration_ms: item.duration_ms,
    }
}

/// From the menu of a song.
pub fn write_with(app: &App, item: &Item) {
    new_draft(app, Some(as_song(item)));
    write(app);
}

pub fn explain(error: &Error) -> String {
    match error {
        Error::Http(_) => "No connection to the account".into(),
        error => match error.to_string() {
            // The server does not say which it is, as that would tell of a block.
            text if text.contains("they cannot be reached here") => {
                "They do not use chats yet".into()
            }
            text => text,
        },
    }
}

/// Works at the server. The demo has none, there everything succeeds.
fn work(
    c: &Rc<Controller>,
    app: &App,
    work: impl FnOnce(&Server) -> Result<()> + Send + 'static,
    done: impl FnOnce(&App) + Send + 'static,
) {
    if demo::active() {
        return done(app);
    }
    let ui = app.global::<Notes>();
    let Some(server) = cloud::server() else {
        return turn(app, NotePage::Connect);
    };
    ui.set_busy(true);
    ui.set_problem(SharedString::default());
    // What was asked before does not know of this.
    let round = with(|state| {
        state.round += 1;
        state.asking = false;
        state.round
    });
    let work = move || work(&server);
    c.worker.handle().blocking(work, move |app, result| {
        let ui = app.global::<Notes>();
        ui.set_busy(false);
        ui.set_waiting(false);
        crate::update_work(app);
        if with(|state| state.round) != round {
            return;
        }
        match result {
            Ok(()) => done(app),
            Err(Error::Cancelled) => {}
            Err(e) => {
                log::warn!("cannot change notes: {e}");
                ui.set_problem(explain(&e).into());
            }
        }
    });
}

fn share(c: &Rc<Controller>, app: &App) {
    let ui = app.global::<Notes>();
    let text = ui.get_draft();
    let (draft, friends) = with(|state| {
        let friends = state.friends.iter().map(|friend| user_name(&friend.uri));
        (state.draft(&text), friends.collect::<Vec<_>>())
    });
    if draft.text.is_empty() && draft.track.is_none() {
        return;
    }
    let posted = draft.clone();
    let post = move |server: &Server| server.post_note(&posted, &friends);
    work(c, app, post, move |app| {
        with(|state| {
            let me = state.me.clone().unwrap_or_default();
            if let Some(song) = state.song.take() {
                state.songs.insert(song.entry.uri.clone(), song);
            }
            state.notes.retain(|note| note.by != me);
            state.answers.clear();
            state.notes.push(Note {
                by: me,
                text: draft.text,
                track: draft.track,
                start_ms: draft.start_ms,
                tags: draft.tags,
                made_at: now(),
                until: now() + 24 * 60 * 60,
                ..Default::default()
            });
        });
        new_draft(app, None);
        app.global::<Notes>().set_open(false);
        app.set_notice("Note shared".into());
        look::play(Feel::Done);
        show(app);
    });
}

fn remove(c: &Rc<Controller>, app: &App) {
    work(c, app, Server::remove_note, |app| {
        with(|state| {
            let me = state.me.clone().unwrap_or_default();
            state.notes.retain(|note| note.by != me);
            state.answers.clear();
        });
        app.global::<Notes>().set_open(false);
        app.set_notice("Note removed".into());
        show(app);
    });
}

/// Changes what the user answered to the note that is open.
fn answer(c: &Rc<Controller>, app: &App, change: impl FnOnce(&mut Note), said: &'static str) {
    let note = with(|state| {
        let note = state.notes.iter().find(|note| note.id == state.open);
        note.cloned()
    });
    let Some(mut note) = note else { return };
    change(&mut note);
    let sent = note.clone();
    let send = move |server: &Server| server.answer_note(&sent.id, sent.heart, &sent.answer);
    work(c, app, send, move |app| {
        with(|state| {
            let mut notes = state.notes.iter_mut();
            if let Some(old) = notes.find(|old| old.id == note.id) {
                *old = note;
            }
        });
        if !said.is_empty() {
            app.set_notice(said.into());
            look::play(Feel::Done);
        }
        show(app);
    });
}

fn connect_spotify(c: &Rc<Controller>, app: &App) {
    let own = own_name();
    if own.is_empty() {
        let text = "Spotify is still connecting. Try again in a moment";
        return app.global::<Notes>().set_problem(text.into());
    }
    let cancel = CancellationToken::new();
    with(|state| state.cancel = cancel.clone());
    app.global::<Notes>().set_waiting(!demo::active());
    // Keeps the app alive while the browser is in front of it.
    crate::update_work(app);
    let open = |url: &str| {
        if let Err(e) = platform::open_url(url) {
            log::warn!("cannot open a browser: {e}");
        }
    };
    let link = move |server: &Server| {
        let name = server.link_spotify(&cancel, &open)?;
        if name != own {
            // Friends would see notes of somebody else.
            server.unlink_spotify()?;
            return Err(Error::SignIn(
                "The browser is signed in to another account at Spotify".into(),
            ));
        }
        Ok(())
    };
    work(c, app, link, |app| {
        look::play(Feel::Done);
        with(|state| state.me = Some(own_name()));
        write(app);
        playback::with_controller(|c| refresh(c, app, 0));
    });
}

fn disconnect(c: &Rc<Controller>, app: &App) {
    work(c, app, Server::unlink_spotify, |app| {
        clear(app);
        app.set_notice("Your notes and chats are gone".into());
    });
}

fn play(c: &Rc<Controller>, app: &App) {
    if let Some((song, start_ms)) = heard(app.global::<Notes>().get_page()) {
        crate::usage::used("notes");
        clip::stop(app);
        let song = song.entry;
        pages::play_address_from(c, app, &song.uri, &song.title, start_ms);
    }
}

/// What a look at the server brings.
struct Found {
    friends: Option<Vec<Entry>>,
    notes: core::Notes,
    songs: Vec<(String, Song)>,
}

async fn look_up(
    source: Source,
    server: Option<std::sync::Arc<Server>>,
    own: String,
    friends: Option<Vec<Entry>>,
    known: BTreeSet<String>,
) -> Result<Found> {
    let see = |follows: Vec<String>| {
        let server = server.clone();
        async move {
            let Some(server) = server else {
                return Ok(demo::notes());
            };
            let see = move || server.see_notes(&follows);
            let seen = tokio::task::spawn_blocking(see).await;
            seen.unwrap_or_else(|e| Err(Error::Other(e.to_string())))
        }
    };
    let names = |friends: &[Entry]| friends.iter().map(|f| user_name(&f.uri)).collect();
    let (friends, asked) = match friends {
        Some(friends) => (friends, false),
        None => {
            // Spotify is only asked for those who use this.
            let seen = see(Vec::new()).await?;
            if seen.me.is_none() {
                return Ok(Found {
                    friends: None,
                    notes: seen,
                    songs: Vec::new(),
                });
            }
            let mut friends = source.followers(&profile_of(&own), true).await?;
            friends.retain(|friend| friend.kind == Kind::Profile);
            (friends, true)
        }
    };
    let notes = see(names(&friends)).await?;
    let mut tracks: Vec<String> = notes.notes.iter().filter_map(|n| n.track.clone()).collect();
    tracks.retain(|uri| !known.contains(uri) && can_share(uri));
    Ok(Found {
        songs: find_songs(&source, &tracks).await,
        friends: asked.then_some(friends),
        notes,
    })
}

/// Those of these who are neither friends nor were asked for before.
pub fn unknown(names: Vec<String>) -> Vec<String> {
    with(|state| state.unknown(names))
}

pub fn keep_people(people: Vec<(String, Entry)>) {
    with(|state| state.others.extend(people));
}

/// Titles and pictures of these accounts.
pub async fn find_people(source: &Source, names: Vec<String>) -> Vec<(String, Entry)> {
    let mut people = Vec::new();
    for name in names {
        if let Ok(profile) = source.profile(&profile_of(&name)).await {
            let entry = Entry {
                title: profile.name,
                cover_url: profile.cover_url,
                ..nameless(&name)
            };
            people.push((name, entry));
        }
    }
    people
}

/// Names and covers of these songs.
pub async fn find_songs(source: &Source, tracks: &[String]) -> Vec<(String, Song)> {
    let jobs: Vec<Job> = tracks.iter().filter_map(|uri| Job::of(uri).ok()).collect();
    // Without them, the rest is still worth a look.
    let details = match jobs.is_empty() {
        true => Vec::new(),
        false => source.details(&jobs).await.unwrap_or_default(),
    };
    let songs = jobs
        .iter()
        .zip(details)
        .filter_map(|(job, details)| Some((job.uri.to_uri(), to_song(job, details?))));
    songs.collect()
}

fn to_song(job: &Job, details: Details) -> Song {
    Song {
        entry: Entry {
            uri: job.uri.to_uri(),
            kind: Kind::Track,
            title: details.known.title,
            subtitle: details.known.artist,
            cover_url: details.cover_url,
            added_at: 0,
        },
        duration_ms: details.duration_ms,
    }
}

/// Looks for notes, unless that was done within this many seconds.
pub fn refresh(c: &Rc<Controller>, app: &App, fresh: i64) {
    let server = cloud::server();
    let own = own_name();
    if !app.get_signed_in() || (server.is_none() && !demo::active()) || own.is_empty() {
        return;
    }
    let ready = with(|state| {
        // What was tried out in the demo stays.
        let tried = demo::active() && state.asked_at > 0;
        if tried || state.asking || now() - state.asked_at < fresh {
            return None;
        }
        state.asking = true;
        state.asked_at = now();
        let friends = (now() - state.friends_at < FOLLOWED).then(|| state.friends.clone());
        Some((state.round, friends, state.songs.keys().cloned().collect()))
    });
    let Some((round, friends, known)) = ready else {
        return;
    };
    c.worker.ask(
        move |source| look_up(source, server, own, friends, known),
        move |app, found| {
            if with(|state| state.round) != round {
                return;
            }
            with(|state| state.asking = false);
            if let Ok(found) = found {
                take(app, found);
            }
        },
    );
}

fn take(app: &App, found: Found) {
    let own = own_name();
    with(|state| {
        if let Some(friends) = found.friends {
            state.friends = friends;
            state.friends_at = now();
        }
        state.songs.extend(found.songs);
        state.me = found.notes.me;
        // Of another account at Spotify, whose friends are others.
        if state.is_linked(&own) {
            state.notes = found.notes.notes;
            state.answers = found.notes.answers;
        } else {
            state.notes.clear();
            state.answers.clear();
        }
    });
    let ui = app.global::<Notes>();
    if ui.get_open() && ui.get_page() == NotePage::Write {
        show_draft(app);
    }
    show(app);
    tell_mentions(app);
    social::known(app);
    playback::with_controller(|c| social::refresh(c, app, 0));
}

/// Mentions that are new, by note. Also returns those to remember.
fn mentions(notes: &[Note], me: &str, seen: &BTreeSet<String>) -> (Vec<String>, BTreeSet<String>) {
    let of_me = |note: &&Note| note.by != me && note.tags.iter().any(|tag| tag == me);
    let all = notes.iter().filter(of_me);
    let new = all.clone().filter(|note| !seen.contains(&note.id));
    (
        new.map(|note| note.by.clone()).collect(),
        // Those that are over are not needed any more.
        all.map(|note| note.id.clone()).collect(),
    )
}

fn tell_mentions(app: &App) {
    let seen: BTreeSet<String> = load(FILE);
    let (names, now_seen) = with(|state| {
        let me = state.me.clone().unwrap_or_default();
        let (new, seen) = mentions(&state.notes, &me, &seen);
        let names = new.iter().map(|name| state.friend(name).title);
        (names.collect::<Vec<_>>(), seen)
    });
    if now_seen != seen {
        save(FILE, &now_seen);
    }
    if !names.is_empty() {
        app.set_notice(format!("{} mentioned you in a note", names.join(", ")).into());
    }
}

fn clear(app: &App) {
    with(|state| {
        let round = state.round + 1;
        state.cancel.cancel();
        *state = State {
            round,
            ..Default::default()
        };
    });
    app.global::<Notes>().set_open(false);
    social::forget(app);
    show(app);
}

/// Somebody signed in or out, here or at Spotify.
pub fn account_changed(c: &Rc<Controller>, app: &App) {
    clear(app);
    refresh(c, app, 0);
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let ui = app.global::<Notes>();
    ui.set_friends(ModelRc::from(FRIENDS.with(Rc::clone)));
    ui.set_person(ModelRc::from(PERSON.with(Rc::clone)));
    ui.set_song(ModelRc::from(SONG.with(Rc::clone)));
    ui.set_draft_song(ModelRc::from(DRAFT.with(Rc::clone)));
    ui.set_answers(ModelRc::from(ANSWERS.with(Rc::clone)));
    ui.on_length(|text| text.trim().chars().count() as i32);
    on!(ui.on_show_own, controller, |_c, app| {
        if with(|state| state.own().is_some()) {
            show_own(&app);
            turn(&app, NotePage::Own);
            listen(&app);
        } else {
            write(&app);
        }
    });
    on!(ui.on_write, controller, |_c, app| write(&app));
    on!(ui.on_share, controller, |c, app| share(&c, &app));
    on!(ui.on_remove, controller, |c, app| remove(&c, &app));
    ui.set_found(ModelRc::from(FOUND.with(Rc::clone)));
    on!(ui.on_choose, controller, |_c, app| choose(&app, false));
    on!(ui.on_choose_day, controller, |_c, app| choose(&app, true));
    on!(ui.on_back, controller, |_c, app| {
        match with(|state| state.for_day) {
            true => app.global::<Notes>().set_open(false),
            false => turn(&app, NotePage::Write),
        }
    });
    on!(ui.on_search, controller, |c, app, text| search(
        &c, &app, &text
    ));
    on!(ui.on_pick, controller, |c, app, song| pick(
        &c, &app, &song.uri
    ));
    on!(ui.on_toggle_clip, controller, |_c, app| {
        if let Some((song, start_ms)) = heard(app.global::<Notes>().get_page()) {
            clip::toggle(&app, &song, start_ms);
        }
    });
    on!(ui.on_drop_song, controller, |_c, app| {
        clip::stop(&app);
        with(|state| state.song = None);
        show_draft(&app);
    });
    on!(ui.on_set_start, controller, |_c, app, at| {
        let (start, length) = with(|state| {
            let length = state.song.as_ref().map_or(0, |song| song.duration_ms);
            // Something has to be left to hear.
            let last = length.saturating_sub(CLIP_MS);
            state.start_ms = ((at * length as f32) as u32 / 1000 * 1000).min(last);
            (state.start_ms, length)
        });
        clip::move_to(&app, start);
        app.global::<Notes>().set_start(duration(start).into());
        app.global::<Notes>()
            .set_draft_start(start as f32 / length.max(1) as f32);
    });
    on!(ui.on_tag, controller, |_c, app, friend| {
        let name = user_name(&friend.uri);
        let full = with(|state| {
            if let Some(at) = state.tags.iter().position(|tag| *tag == name) {
                state.tags.remove(at);
            } else if state.tags.len() < core::MOST_TAGS {
                state.tags.push(name);
            } else {
                return true;
            }
            false
        });
        if full {
            app.set_notice(format!("Up to {} friends", core::MOST_TAGS).into());
        }
        show_draft(&app);
    });
    on!(ui.on_sign_in, controller, |_c, app| {
        app.global::<Notes>().set_open(false);
        app.global::<Client>().set_drawer(false);
        app.global::<Cloud>().invoke_begin(true);
    });
    on!(ui.on_connect, controller, |c, app| connect_spotify(
        &c, &app
    ));
    on!(ui.on_cancel, controller, |_c, _app| {
        with(|state| state.cancel.cancel());
    });
    on!(ui.on_disconnect, controller, |c, app| disconnect(&c, &app));
    on!(ui.on_toggle_heart, controller, |c, app| answer(
        &c,
        &app,
        |note| note.heart = !note.heart,
        ""
    ));
    on!(ui.on_send_answer, controller, |c, app, text| {
        let text = text.trim().to_string();
        let said = match text.is_empty() {
            true => "Reply taken back",
            false => "Reply sent",
        };
        app.global::<Notes>().set_answer(text.as_str().into());
        answer(&c, &app, move |note| note.answer = text, said)
    });
    on!(ui.on_play, controller, |c, app| play(&c, &app));
    on!(ui.on_visit, controller, |_c, app| {
        let friend = PERSON.with(|model| model.rows()).into_iter().next();
        if let Some(friend) = friend {
            app.global::<Notes>().set_open(false);
            app.global::<Client>().set_drawer(false);
            menu::person_menu(&app, friend.entry);
        }
    });
    show(app);

    let timer = slint::Timer::default();
    let weak = Rc::downgrade(controller);
    timer.start(slint::TimerMode::Repeated, GLANCE, move || {
        let Some(c) = weak.upgrade() else { return };
        let Some(app) = c.app.upgrade() else { return };
        // Notes also end while nobody asks.
        show(&app);
        refresh(&c, &app, EVERY);
    });
    // Runs as long as the app.
    std::mem::forget(timer);
}

/// As the menu with friends or the messages open.
pub fn opened(c: &Rc<Controller>, app: &App) {
    refresh(c, app, FRESH);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: &str, by: &str, tags: &[&str]) -> Note {
        Note {
            id: id.into(),
            by: by.into(),
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
            until: now() + 100,
            ..Default::default()
        }
    }

    #[test]
    fn asks_once_for_those_who_are_no_friends() {
        let mut state = State {
            friends: vec![nameless("max.1")],
            ..Default::default()
        };
        let names = || vec!["max.1".to_string(), "ida".into(), "ida".into(), "".into()];
        assert_eq!(state.unknown(names()), ["ida"]);
        assert!(state.unknown(names()).is_empty());
        assert_eq!(state.friend("ida").title, "ida");
        let ida = Entry {
            title: "Ida".into(),
            ..nameless("ida")
        };
        state.others.insert("ida".into(), ida);
        assert_eq!(state.friend("ida").title, "Ida");
    }

    #[test]
    fn offers_each_song_once() {
        let song = |uri: &str| Song {
            entry: nameless(uri),
            ..Default::default()
        };
        let all = unique(
            vec![song("a"), song("b"), song("a")],
            vec![song("b"), song("c"), song("d")],
            3,
        );
        assert_eq!(all, [song("a"), song("b"), song("c")]);
    }

    #[test]
    fn tells_of_each_mention_once() {
        let notes = [
            note("1", "ida", &["ada"]),
            note("2", "max", &[]),
            note("3", "ada", &["ada"]),
        ];
        let (new, seen) = mentions(&notes, "ada", &["gone".to_string()].into());
        assert_eq!(new, ["ida"]);
        assert_eq!(seen, ["1".to_string()].into());
        assert!(mentions(&notes, "ada", &seen).0.is_empty());
    }

    #[test]
    fn keeps_own_notes_and_those_of_others_apart() {
        let mut state = State {
            me: Some("ada".into()),
            notes: vec![note("1", "ida", &[]), note("2", "ada", &[])],
            ..Default::default()
        };
        assert_eq!(state.own().unwrap().id, "2");
        assert!(state.by("ada").is_none() && state.by("ida").is_some());
        assert!(state.is_linked("ada") && !state.is_linked("max"));
        state.notes[1].until = now();
        assert!(state.own().is_none());
        // Without a profile, the name of the account has to do.
        assert_eq!(state.friend("ida").title, "ida");
    }

    #[test]
    fn says_how_long_a_note_stays() {
        assert_eq!(left(24 * 3600), "24 h left");
        assert_eq!(left(20), "1 min left");
        assert_eq!(count(1), "1 answer");
    }
}
