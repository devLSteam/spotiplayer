//! Audio dramas: albums that tell one story in many short tracks. Each has a
//! bookmark of its own, so music in between does not lose the place.
//! UI thread only.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use slint::ComponentHandle;
use spotiplayer_core::browse::{Entry, Kind};
use spotiplayer_player::{Command, Context, Item, Repeat};

use crate::account::{load, now, save};
use crate::covers::Row;
use crate::menu::{Menu, Target};
use crate::{library, pages, playback, App, Client, Controller, Icons, Sheet};

const FILE: &str = "dramas.json";
/// Albums with fewer tracks tell nobody anything about their names.
const MIN_PARTS: usize = 5;
/// After such a break, in seconds, it goes on a little earlier.
const LONG_BREAK: i64 = 10 * 60;
const REWIND_MS: u32 = 10_000;
/// What is left may be the credits, in parts of the whole.
const OVER: f64 = 0.985;
/// Jumps shorter than this are no mistake to come back from.
const FAR_MS: u64 = 60_000;
/// A mistake is offered to be undone for so long, in seconds.
const UNDO: i64 = 24 * 60 * 60;
/// Dramas whose parts are kept; of the others only that they were heard.
const MAX_OPEN: usize = 60;

/// Series and words that are never music.
const KNOWN: [&str; 22] = [
    "hörspiel",
    "die drei ???",
    "die drei !!!",
    "drei fragezeichen",
    "tkkg",
    "fünf freunde",
    "bibi blocksberg",
    "bibi & tina",
    "bibi und tina",
    "benjamin blümchen",
    "john sinclair",
    "gabriel burns",
    "point whitmark",
    "professor van dusen",
    "larry brent",
    "dorian hunter",
    "hui buh",
    "pumuckl",
    "die playmos",
    "hanni und nanni",
    "der kleine drache kokosnuss",
    "audio drama",
];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Part {
    uri: String,
    title: String,
    ms: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Spot {
    part: usize,
    position_ms: u32,
    /// When the user was there.
    at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Place {
    entry: Entry,
    parts: Vec<Part>,
    spot: Spot,
    over: bool,
    /// Where the user was before they jumped.
    before: Option<Spot>,
}

impl Place {
    fn total(&self) -> u64 {
        self.parts.iter().map(|part| u64::from(part.ms)).sum()
    }

    /// Where a part begins.
    fn start_of(&self, part: usize) -> u64 {
        let before = self.parts.iter().take(part);
        before.map(|part| u64::from(part.ms)).sum()
    }

    fn heard(&self) -> u64 {
        self.start_of(self.spot.part) + u64::from(self.spot.position_ms)
    }

    fn is_over(&self) -> bool {
        self.over || (self.total() > 0 && self.heard() as f64 > self.total() as f64 * OVER)
    }

    fn is_begun(&self) -> bool {
        !self.is_over() && self.heard() > 0
    }

    /// The part and the place in it.
    fn at(&self, ms: u64) -> (usize, u32) {
        let mut left = ms;
        for (index, part) in self.parts.iter().enumerate() {
            if left < u64::from(part.ms) || index + 1 == self.parts.len() {
                return (index, left.min(u64::from(part.ms)) as u32);
            }
            left -= u64::from(part.ms);
        }
        (0, 0)
    }

    /// All lengths are known, so it can be shown as one.
    fn is_whole(&self) -> bool {
        !self.parts.is_empty() && self.parts.iter().all(|part| part.ms > 0)
    }

    fn left(&self) -> String {
        let minutes = (self.total().saturating_sub(self.heard())).div_ceil(60_000);
        match minutes {
            0..60 => format!("{minutes} min left"),
            _ => format!("{} h {} min left", minutes / 60, minutes % 60),
        }
    }

    /// Where to go on after `now - at` seconds without it.
    fn resume(&self, now: i64) -> (usize, u32) {
        if self.is_over() {
            return (0, 0);
        }
        let rewind = match now - self.spot.at > LONG_BREAK {
            true => REWIND_MS,
            false => 0,
        };
        let position = self.spot.position_ms.saturating_sub(rewind);
        (self.spot.part, position)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    /// What the user said about albums and artists.
    albums: HashMap<String, bool>,
    artists: HashMap<String, bool>,
    places: HashMap<String, Place>,
    /// Shuffle and repeat of the music, to put them back after it.
    music: Option<(bool, Repeat)>,
}

impl Kept {
    /// Up to 2.10, albums were taken for dramas while their names were loading.
    fn without_music(mut self) -> Self {
        let (albums, artists) = (&self.albums, &self.artists);
        self.places.retain(|uri, place| {
            let (title, artist) = (&place.entry.title, &place.entry.subtitle);
            let parts = place.parts.iter();
            let titles: Vec<&str> = parts.map(|p| title_of(&p.title, p.ms)).collect();
            let said = albums.get(uri).or_else(|| artists.get(artist));
            // Of old ones, the parts are gone.
            said.is_some() || titles.is_empty() || looks_like(title, artist, &titles)
        });
        self
    }
}

#[derive(Default)]
struct State {
    kept: Kept,
    /// Whose names look like a drama.
    found: HashSet<String>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn change<T>(change: impl FnOnce(&mut Kept) -> T) -> T {
    let result = STATE.with_borrow_mut(|state| change(&mut state.kept));
    STATE.with_borrow(|state| save(FILE, &state.kept));
    result
}

fn read<T>(uri: &str, read: impl FnOnce(&Place) -> T) -> Option<T> {
    STATE.with_borrow(|state| state.kept.places.get(uri).map(read))
}

pub fn restore() {
    STATE.set(State {
        kept: load::<Kept>(FILE).without_music(),
        ..Default::default()
    });
}

pub fn kept() -> Kept {
    STATE.with_borrow(|state| state.kept.clone())
}

/// Takes over what the account says.
pub fn replace(app: &App, other: Kept) {
    change(|kept| {
        let music = kept.music.take();
        *kept = Kept {
            music,
            ..other.without_music()
        };
    });
    show(app);
}

/// Adds what is not known here, and what was heard later.
pub fn merge(other: Kept) {
    let other = other.without_music();
    change(|kept| {
        for (uri, on) in other.albums {
            kept.albums.entry(uri).or_insert(on);
        }
        for (name, on) in other.artists {
            kept.artists.entry(name).or_insert(on);
        }
        for (uri, place) in other.places {
            let known = kept.places.get(&uri);
            if known.is_none_or(|known| known.spot.at < place.spot.at) {
                kept.places.insert(uri, place);
            }
        }
    });
}

/// "… (Teil 12)", "Kapitel 3", "Track 04" and "… - 07".
fn is_numbered(title: &str) -> bool {
    const WORDS: [&str; 7] = [
        "teil",
        "kapitel",
        "part",
        "chapter",
        "track",
        "szene",
        "abschnitt",
    ];
    let title = title.to_lowercase();
    let words: Vec<&str> = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let number = |word: &&str| word.len() <= 3 && word.bytes().all(|c| c.is_ascii_digit());
    let named = |pair: &[&str]| WORDS.contains(&pair[0]) && number(&pair[1]);
    // A bare number at the end is written with a zero there.
    let counted = |word: &&str| word.len() >= 2 && word.starts_with('0') && number(word);
    words.windows(2).any(named) || words.last().is_some_and(counted)
}

/// Titles that are not known yet are empty.
fn looks_like(album: &str, artist: &str, titles: &[&str]) -> bool {
    if titles.len() < MIN_PARTS {
        return false;
    }
    let titles = titles.iter().filter(|title| !title.is_empty());
    let (numbered, all) = titles.fold((0, 0), |(numbered, all), title| {
        (numbered + usize::from(is_numbered(title)), all + 1)
    });
    let (album, artist) = (album.to_lowercase(), artist.to_lowercase());
    let known = |name: &&str| artist.contains(name) || album.contains(name);
    (all >= MIN_PARTS && numbered * 10 >= all * 6) || KNOWN.iter().any(known)
}

/// Until its details are there, a track is called "Track 3", which says nothing
/// about it. It has no length then.
fn title_of(title: &str, ms: u32) -> &str {
    match ms {
        0 => "",
        _ => title,
    }
}

fn name_of(item: &Item) -> &str {
    title_of(&item.title, item.duration_ms)
}

/// Looks whether an album is a drama, once its tracks are known.
fn look_at(uri: &str, album: &str, artist: &str, titles: &[&str]) {
    if Kind::of(uri) == Some(Kind::Album) && looks_like(album, artist, titles) {
        STATE.with_borrow_mut(|state| state.found.insert(uri.into()));
    }
}

/// What the user said counts more than how it looks.
pub fn is(uri: &str, artist: &str) -> bool {
    STATE.with_borrow(|state| {
        let kept = &state.kept;
        let said = kept.albums.get(uri).or_else(|| kept.artists.get(artist));
        said.copied()
            .unwrap_or_else(|| state.found.contains(uri) || kept.places.contains_key(uri))
    })
}

fn artist_of(context: &Context, items: &[Item]) -> String {
    let list = library::by_address(&context.uri).and_then(library::find);
    match list.filter(|list| !list.artist.is_empty()) {
        Some(list) => list.artist.into(),
        None => items.first().map_or(String::new(), |i| i.artist.clone()),
    }
}

/// Prepares to play a list. Gives the item to start with and the place in it
/// if this is a drama.
pub fn open(context: &Context, items: &mut [Item], start: Option<usize>) -> Option<(usize, u32)> {
    if Kind::of(&context.uri) != Some(Kind::Album) || items.is_empty() {
        return None;
    }
    let artist = artist_of(context, items);
    let titles: Vec<&str> = items.iter().map(name_of).collect();
    look_at(&context.uri, &context.title, &artist, &titles);
    if !is(&context.uri, &artist) {
        return None;
    }
    quiet_down();
    items.iter_mut().for_each(|item| item.spoken = true);
    let parts = parts_of(items);
    Some(change(|kept| {
        let place = kept.places.entry(context.uri.clone()).or_default();
        place.entry = Entry {
            uri: context.uri.clone(),
            kind: Kind::Album,
            title: context.title.clone(),
            subtitle: artist,
            cover_url: items[0].cover_url.clone(),
            added_at: 0,
        };
        // Parts may be hidden or in another order than the last time.
        if place.parts != parts {
            let spot = place.parts.get(place.spot.part);
            let same = spot.and_then(|old| parts.iter().position(|part| part.uri == old.uri));
            if same != Some(place.spot.part) {
                place.before = None;
            }
            match same {
                Some(part) => place.spot.part = part,
                None => place.spot = Spot::default(),
            }
            place.parts = parts;
        }
        let there = place.resume(now());
        let to = match start {
            Some(part) if part != there.0 => (part, 0),
            _ => there,
        };
        jump(place, place.start_of(to.0) + u64::from(to.1));
        to
    }))
}

fn parts_of(items: &[Item]) -> Vec<Part> {
    let part = |item: &Item| Part {
        uri: item.uri.clone(),
        title: item.title.clone(),
        ms: item.duration_ms,
    };
    items.iter().map(part).collect()
}

/// The lengths and names may come after the list. True if there was news.
pub fn learn(context: &str) -> bool {
    if read(context, Place::is_whole) != Some(false) {
        return false;
    }
    let list = library::by_address(context).and_then(library::items);
    let Some((_, items)) = list else { return false };
    let items: Vec<Item> = items.into_iter().map(|(_, item)| item).collect();
    let parts = parts_of(&items);
    let same = |place: &Place| {
        let known = place.parts.iter().map(|part| &part.uri);
        known.eq(parts.iter().map(|part| &part.uri)) && place.parts != parts
    };
    if read(context, same) != Some(true) {
        return false;
    }
    change(|kept| {
        if let Some(place) = kept.places.get_mut(context) {
            place.parts = parts;
        }
    });
    true
}

/// Their series, and the one for children.
pub fn is_three_detectives(artist: &str) -> bool {
    let artist = artist.to_lowercase();
    artist.contains("drei ???") || artist.contains("drei fragezeichen")
}

/// Keeps the way back if the user goes far.
fn jump(place: &mut Place, to: u64) {
    if place.is_begun() && place.heard().abs_diff(to) > FAR_MS {
        place.before = Some(place.spot.clone());
    }
    let (part, position_ms) = place.at(to);
    place.over = false;
    place.spot = Spot {
        part,
        position_ms,
        at: now(),
    };
}

/// A track of the queue was picked.
pub fn jumped(context: &str, uri: &str) {
    let known = read(context, |place| {
        let part = place.parts.iter().position(|part| part.uri == uri)?;
        Some(place.start_of(part))
    });
    if let Some(Some(to)) = known {
        change(|kept| kept.places.get_mut(context).map(|place| jump(place, to)));
    }
}

/// The user is here now.
pub fn keep(context: &str, uri: &str, position_ms: u32) {
    let news = read(context, |place| {
        let part = place.parts.iter().position(|part| part.uri == uri)?;
        // At the end the player stands at the start of the last part.
        let ended = place.over && position_ms == 0;
        let same = (place.spot.part, place.spot.position_ms) == (part, position_ms);
        (!ended && !same).then_some(part)
    });
    let Some(Some(part)) = news else { return };
    change(|kept| {
        if let Some(place) = kept.places.get_mut(context) {
            place.over = false;
            place.spot = Spot {
                part,
                position_ms,
                at: now(),
            };
        }
    });
}

/// A part played to its end. True if it was the last one.
pub fn ended(context: &str, uri: &str) -> bool {
    let last = read(context, |place| {
        place.parts.last().is_some_and(|part| part.uri == uri)
    });
    if last != Some(true) {
        return false;
    }
    change(|kept| {
        if let Some(place) = kept.places.get_mut(context) {
            place.over = true;
            place.before = None;
            place.spot.at = now();
        }
        // The long lists of old ones are not needed any more.
        let mut old: Vec<_> = kept.places.values_mut().filter(|p| p.over).collect();
        old.sort_by_key(|place| std::cmp::Reverse(place.spot.at));
        for place in old.into_iter().skip(MAX_OPEN) {
            place.parts.clear();
        }
    });
    true
}

pub fn is_last(context: &str, uri: &str) -> bool {
    let last = |place: &Place| place.parts.last().is_some_and(|part| part.uri == uri);
    read(context, last) == Some(true)
}

pub fn is_over(context: &str) -> bool {
    read(context, |place| place.over) == Some(true)
}

/// What came before this part, and the length of all of it.
pub fn span(context: &str, uri: &str) -> Option<(u64, u64)> {
    read(context, |place| {
        let part = place.parts.iter().position(|part| part.uri == uri)?;
        place
            .is_whole()
            .then(|| (place.start_of(part), place.total()))
    })
    .flatten()
}

/// Whether this track plays as a part of a drama.
pub fn tells(context: &str, uri: &str) -> bool {
    let artist = read(context, |place| {
        let mut parts = place.parts.iter();
        let part = parts.any(|part| part.uri == uri);
        part.then(|| place.entry.subtitle.clone())
    });
    artist.flatten().is_some_and(|artist| is(context, &artist))
}

/// Plays from this place of the whole story.
pub fn go_to(context: &str, ms: u64) {
    let to = change(|kept| {
        let place = kept.places.get_mut(context)?;
        jump(place, ms);
        Some((place.spot.part, place.spot.position_ms))
    });
    if let Some((part, position_ms)) = to {
        play(context, part, position_ms);
    }
}

/// Without asking Spotify for the list again.
fn play(uri: &str, start: usize, position_ms: u32) {
    let list = read(uri, |place| {
        let item = |part: &Part| Item {
            uri: part.uri.clone(),
            title: part.title.clone(),
            artist: place.entry.subtitle.clone(),
            album: place.entry.title.clone(),
            cover_url: place.entry.cover_url.clone(),
            duration_ms: part.ms,
            file: library::file(&part.uri),
            suggested: false,
            spoken: true,
        };
        let context = Context {
            uri: uri.into(),
            kind: "Album".into(),
            title: place.entry.title.clone(),
        };
        (context, place.parts.iter().map(item).collect::<Vec<_>>())
    });
    if let Some((context, items)) = list.filter(|(_, items)| !items.is_empty()) {
        quiet_down();
        playback::send(Command::Open {
            context,
            items,
            start: Some(start),
            position_ms,
        });
    }
}

/// Goes on with a drama that was begun. False if there is none.
pub fn resume(uri: &str) -> bool {
    let there = read(uri, |place| {
        let open = place.is_begun() && place.is_whole();
        (open && is(uri, &place.entry.subtitle)).then(|| place.resume(now()))
    });
    let Some(Some((part, position_ms))) = there else {
        return false;
    };
    playback::save();
    play(uri, part, position_ms);
    true
}

/// Stories are told in their order, and only once.
pub fn quiet_down() {
    let Some((shuffle, repeat)) = playback::modes() else {
        return;
    };
    change(|kept| *kept.music.get_or_insert((shuffle, repeat)));
    playback::send(Command::SetShuffle(false));
    playback::send(Command::SetRepeat(Repeat::Off));
}

/// Music plays again, as the user had it.
pub fn music_again() {
    if STATE.with_borrow(|state| state.kept.music.is_none()) {
        return;
    }
    if let Some((shuffle, repeat)) = change(|kept| kept.music.take()) {
        playback::send(Command::SetShuffle(shuffle));
        playback::send(Command::SetRepeat(repeat));
    }
}

/// How far a track of a drama was heard, from 0 to 1.
pub fn heard(context: &str, uri: &str) -> f32 {
    let heard = read(context, |place| {
        let part = place.parts.iter().position(|part| part.uri == uri)?;
        Some(match part.cmp(&place.spot.part) {
            _ if place.is_over() => 1.0,
            std::cmp::Ordering::Less => 1.0,
            std::cmp::Ordering::Equal => {
                place.spot.position_ms as f32 / place.parts[part].ms.max(1) as f32
            }
            std::cmp::Ordering::Greater => 0.0,
        })
    });
    heard.flatten().unwrap_or(0.0)
}

/// The dramas to go on with, the latest first.
pub fn begun() -> Vec<Row> {
    let mut places: Vec<Place> = STATE.with_borrow(|state| {
        let kept = &state.kept;
        let open = |place: &&Place| place.is_begun();
        kept.places.values().filter(open).cloned().collect()
    });
    places.retain(|place| is(&place.entry.uri, &place.entry.subtitle));
    places.sort_by_key(|place| std::cmp::Reverse(place.spot.at));
    let row = |place: Place| Row {
        note: match place.is_whole() {
            true => place.left(),
            false => place.entry.subtitle.clone(),
        },
        progress: (place.heard() as f64 / place.total().max(1) as f64) as f32,
        entry: place.entry,
        ..Default::default()
    };
    places.into_iter().map(row).collect()
}

/// For albums of artists that tell stories: heard, begun or new.
pub fn note(album: &Entry, artist: &str) -> Option<String> {
    if album.kind != Kind::Album {
        return None;
    }
    let known = read(&album.uri, |place| match place.is_over() {
        true => Some("Heard".to_string()),
        false => place.is_begun().then(|| place.left()),
    });
    let series = || {
        STATE.with_borrow(|state| {
            let kept = &state.kept;
            let mut places = kept.places.values();
            kept.artists
                .get(artist)
                .copied()
                .unwrap_or_else(|| places.any(|place| place.entry.subtitle == artist))
        })
    };
    known.flatten().or_else(|| series().then(|| "New".into()))
}

/// The rows of an artist with these notes.
pub fn noted(mut rows: Vec<Row>, artist: &str) -> Vec<Row> {
    for row in &mut rows {
        if let Some(note) = note(&row.entry, artist) {
            row.note = note;
        }
    }
    rows
}

/// Shows on the opened list where the user is.
pub fn show(app: &App) {
    let open = app.get_open();
    let (uri, client) = (open.uri.as_str(), app.global::<Client>());
    if Kind::of(uri) != Some(Kind::Album) {
        client.set_drama(false);
        return;
    }
    if let Some((_, items)) = library::items(open.id) {
        let titles: Vec<&str> = items.iter().map(|(_, item)| name_of(item)).collect();
        look_at(uri, &open.title, &open.artist, &titles);
    }
    let on = is(uri, &open.artist);
    let begun = |place: &Place| place.is_begun() && place.is_whole();
    let there = read(uri, |place| begun(place).then(|| place.left()));
    let back = read(uri, |place| {
        let before = place.before.as_ref()?;
        let position = crate::worker::duration(before.position_ms);
        (now() - before.at < UNDO).then(|| format!("Back to {} • {position}", before.part + 1))
    });
    client.set_drama(on);
    client.set_drama_at(there.flatten().filter(|_| on).unwrap_or_default().into());
    client.set_drama_back(back.flatten().filter(|_| on).unwrap_or_default().into());
    library::show_heard(open.id);
}

pub fn connect(app: &App) {
    let client = app.global::<Client>();
    let weak = app.as_weak();
    client.on_drama_restart(move || {
        if let Some(app) = weak.upgrade() {
            playback::save();
            go_to(&app.get_open().uri, 0);
            show(&app);
        }
    });
    let weak = app.as_weak();
    client.on_drama_undo(move || {
        let Some(app) = weak.upgrade() else { return };
        let uri = app.get_open().uri;
        let before = change(|kept| kept.places.get_mut(uri.as_str())?.before.take());
        if let Some(before) = before {
            let to = read(&uri, |place| place.start_of(before.part));
            go_to(&uri, to.unwrap_or(0) + u64::from(before.position_ms));
            // This was the way back, not another mistake.
            change(|kept| {
                if let Some(place) = kept.places.get_mut(uri.as_str()) {
                    place.before = None;
                }
            });
            show(&app);
        }
    });
}

/// Turns it on or off for an album, and offers the same for its artist.
pub fn set(app: &App, uri: &str, artist: &str, on: bool) {
    let known = change(|kept| {
        kept.albums.insert(uri.into(), on);
        kept.artists.get(artist).copied()
    });
    if on && playback::context_uri().as_deref() == Some(uri) {
        // It plays already, so its bookmark begins here.
        let current = playback::current().map(|item| item.uri);
        let list = library::by_address(uri).and_then(library::items);
        if let Some((context, items)) = list {
            let mut items: Vec<Item> = items.into_iter().map(|(_, item)| item).collect();
            let start = items
                .iter()
                .position(|item| Some(&item.uri) == current.as_ref());
            open(&context, &mut items, start);
            playback::save();
        }
    }
    playback::show_again(app);
    show(app);
    if artist.is_empty() || known == Some(on) {
        return;
    }
    let icons = app.global::<Icons>();
    let mut menu = Menu::default();
    menu.add(
        "all",
        icons.get_artist(),
        &format!("Everything by {artist}"),
    );
    menu.add("this", icons.get_album(), "Only this album");
    let sheet = app.global::<Sheet>();
    sheet.set_title(if on { "Audio drama" } else { "Music" }.into());
    sheet.set_subtitle("What else is one?".into());
    menu.show(app, Target::Drama(artist.into(), on));
}

/// The artist tells stories, or does not.
pub fn set_artist(app: &App, artist: &str, on: bool) {
    change(|kept| {
        kept.artists.insert(artist.into(), on);
    });
    playback::show_again(app);
    show(app);
}

/// The number of an episode, such as 12 of "Folge 12: The Clock".
fn number_of(title: &str) -> Option<u32> {
    let mut numbers = title.split(|c: char| !c.is_ascii_digit());
    numbers.find(|part| !part.is_empty())?.parse().ok()
}

/// The episode after this one. `albums` begin with the latest.
fn after<'a>(albums: &'a [Entry], uri: &str, title: &str) -> Option<&'a Entry> {
    let next = number_of(title).and_then(|number| {
        let mut albums = albums.iter();
        albums.find(|album| number_of(&album.title) == Some(number + 1))
    });
    // Without numbers, it is the one that came out later.
    let later = || {
        let index = albums.iter().position(|album| album.uri == uri)?;
        albums.get(index.checked_sub(1)?)
    };
    next.or_else(|| later().filter(|_| number_of(title).is_none()))
}

/// Offers the next episode after the end of one.
pub fn offer_next(c: &Controller, context: &Context, track: &str) {
    let artist = library::links(track).and_then(|links| Some(links.artists.first()?.uri.clone()));
    let Some(artist) = artist else { return };
    let (uri, title) = (context.uri.clone(), context.title.clone());
    c.worker.ask(
        move |source| async move { source.artist(&artist).await },
        move |app, page| {
            let Ok(page) = page else { return };
            // The user may do something else by now.
            if app.global::<Sheet>().get_open() || app.global::<crate::Playback>().get_playing() {
                return;
            }
            let Some(next) = after(&page.albums, &uri, &title) else {
                return;
            };
            let icons = app.global::<Icons>();
            let mut menu = Menu::default();
            menu.add("play", icons.get_play(), "Play");
            menu.add("no", icons.get_close(), "Not now");
            let sheet = app.global::<Sheet>();
            sheet.set_cover(Default::default());
            sheet.set_title(next.title.as_str().into());
            sheet.set_subtitle("Next episode".into());
            menu.show(app, Target::Episode(next.clone()));
        },
    );
}

pub fn play_episode(c: &Rc<Controller>, app: &App, episode: &Entry) {
    if !resume(&episode.uri) {
        pages::play_address(c, app, &episode.uri, &episode.title);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(lengths: &[u32]) -> Place {
        let part = |(index, ms): (usize, &u32)| Part {
            uri: format!("part{index}"),
            title: String::new(),
            ms: *ms,
        };
        Place {
            parts: lengths.iter().enumerate().map(part).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn tells_stories_from_music() {
        let story: Vec<String> = (1..30)
            .map(|n| format!("222 - und der Fluch (Teil {n:02})"))
            .collect();
        let story: Vec<&str> = story.iter().map(String::as_str).collect();
        assert!(looks_like("Folge 222", "Somebody", &story));
        assert!(!looks_like("Folge 222", "Somebody", &story[..3]));
        let songs = [
            "Shine On (Part 1)",
            "Money",
            "Time",
            "Breathe",
            "1999",
            "Us",
        ];
        assert!(!looks_like("Best of", "Some Band", &songs));
        assert!(looks_like("Intro", "Die drei ???", &songs));
        assert!(is_numbered("Kapitel 3") && is_numbered("The Clock - 07"));
        assert!(!is_numbered("Summer of 69") && !is_numbered("Party 4 You"));
    }

    #[test]
    fn waits_for_the_names() {
        let names: Vec<String> = (1..8).map(|n| format!("Track {n}")).collect();
        let loading: Vec<&str> = names.iter().map(|name| title_of(name, 0)).collect();
        assert!(!looks_like("Cocoon", "Somebody", &loading));
        assert!(looks_like("Folge 51", "Die drei ???", &loading));
        let named: Vec<&str> = names.iter().map(|name| title_of(name, 1000)).collect();
        assert!(looks_like("A Story", "Somebody", &named));
    }

    #[test]
    fn forgets_music_that_was_taken_for_a_drama() {
        let album = |title: &str| {
            let mut place = place(&[1000; 7]);
            for (index, part) in place.parts.iter_mut().enumerate() {
                part.title = format!("{title} {index}");
            }
            place
        };
        let mut kept = Kept::default();
        for (uri, title) in [("music", "Song"), ("said", "Song"), ("story", "Kapitel")] {
            kept.places.insert(uri.into(), album(title));
        }
        kept.places.insert("old".into(), Place::default());
        kept.albums.insert("said".into(), true);
        let kept = kept.without_music();
        let mut left: Vec<&str> = kept.places.keys().map(String::as_str).collect();
        left.sort();
        assert_eq!(left, ["old", "said", "story"]);
    }

    #[test]
    fn finds_its_way_through_the_parts() {
        let mut place = place(&[100_000, 200_000, 300_000]);
        assert_eq!(place.at(0), (0, 0));
        assert_eq!(place.at(100_000), (1, 0));
        assert_eq!(place.at(350_000), (2, 50_000));
        assert_eq!(place.at(9_000_000), (2, 300_000));
        place.spot = Spot {
            part: 1,
            position_ms: 50_000,
            at: 1000,
        };
        assert_eq!((place.heard(), place.total()), (150_000, 600_000));
        assert_eq!(place.left(), "8 min left");
        assert_eq!(place.resume(1010), (1, 50_000));
        assert_eq!(place.resume(100_000), (1, 40_000));
    }

    #[test]
    fn knows_the_three_detectives() {
        assert!(is_three_detectives("Die drei ???"));
        assert!(is_three_detectives("Die drei ??? Kids"));
        assert!(!is_three_detectives("Die drei !!!"));
    }

    #[test]
    fn comes_back_from_a_jump() {
        let mut place = place(&[100_000, 200_000, 300_000]);
        jump(&mut place, 250_000);
        assert_eq!(place.before, None);
        jump(&mut place, 260_000);
        assert_eq!(place.before, None);
        jump(&mut place, 0);
        let before = place.before.unwrap();
        assert_eq!((before.part, before.position_ms), (1, 160_000));
    }

    #[test]
    fn keeps_a_place_for_each() {
        let mut one = place(&[100_000, 200_000]);
        one.entry.uri = "one".into();
        let two = place(&[100_000, 200_000]);
        STATE.with_borrow_mut(|state| {
            state.kept.places.insert("one".into(), one);
            state.kept.places.insert("two".into(), two);
        });
        STATE.with_borrow_mut(|state| {
            let place = state.kept.places.get_mut("one").unwrap();
            jump(place, 150_000);
        });
        assert_eq!((heard("one", "part0"), heard("one", "part1")), (1.0, 0.25));
        assert_eq!(heard("two", "part0"), 0.0);
        assert_eq!(span("one", "part1"), Some((100_000, 300_000)));
        assert_eq!(span("one", "a song"), None);
        assert!(is_last("one", "part1") && !is_last("one", "part0"));
    }

    #[test]
    fn knows_the_next_episode() {
        let album = |title: &str| Entry {
            uri: title.into(),
            title: title.into(),
            ..Default::default()
        };
        let albums = [
            album("Folge 12: C"),
            album("Folge 11: B"),
            album("Folge 10: A"),
        ];
        let next = |title: &str| after(&albums, title, title).map(|next| next.title.as_str());
        assert_eq!(next("Folge 11: B"), Some("Folge 12: C"));
        assert_eq!(next("Folge 12: C"), None);
        let albums = [album("New"), album("Old")];
        assert_eq!(after(&albums, "Old", "Old"), Some(&albums[0]));
    }
}
