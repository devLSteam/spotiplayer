//! The pages of phones: what they show, and the way back. UI thread only.

mod artist;
mod callbacks;
mod home;
mod playlists;
mod saved;
mod search;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, Timer, VecModel};
use spotiplayer_core::browse::{ArtistPage, Entry, Found, Kind, NewEpisode};
use spotiplayer_core::uri::{normalize_uri, LIKED_SONGS};
use spotiplayer_core::youtube;
use spotiplayer_player::{Context, Item};

use crate::covers::{EntryModel, Row};
use crate::{
    account, boards, covers, library, playback, App, Client, Controller, Page, Preferences, Shelf,
    YouTube,
};

pub use artist::shown_artist;
pub use callbacks::connect;
pub use home::podcasts_changed;
pub use playlists::{
    add_to_playlist, ask_name, ask_text, create_folder, create_playlist, edit_playlist, tidy,
};
pub use saved::library_changed;
pub use search::SEARCH;

use artist::load_artist;
use home::{load_home, TOP};
use saved::{entry_of, show_library, show_name};
use search::{show_searches, MAX_FOUND};

/// Downloads change something all the time.
const REFRESH_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq)]
enum Place {
    Tab(i32),
    Collection(i32),
    Artist(String),
    /// See [`boards`], with its title.
    Board(String, String),
    Folder(String),
    Recent,
    Listening,
    Downloads,
    Settings,
}

struct Pages {
    /// The way to the current page; begins with a tab.
    way: Vec<Place>,
    tiles: Rc<EntryModel>,
    library: Rc<EntryModel>,
    found: Rc<EntryModel>,
    searches: Rc<EntryModel>,
    recent: Rc<EntryModel>,
    shelves: Shelves,
    artist_shelves: Shelves,
    /// Asked for once.
    asked: bool,
    episodes: Vec<NewEpisode>,
    /// An artist and others like them.
    similar: Option<(String, Vec<Entry>)>,
    typing: Timer,
    /// Counts searches, so late answers are recognised.
    search: u32,
    /// The list with the tracks that were found.
    found_id: i32,
    hits: Found,
    artist: Option<ArtistPage>,
    refreshing: bool,
    /// Where the library was before a folder was opened.
    library_y: f32,
}

thread_local! {
    static PAGES: RefCell<Option<Pages>> = const { RefCell::new(None) };
}

fn with<T>(read: impl FnOnce(&mut Pages) -> T) -> T {
    PAGES.with_borrow_mut(|pages| read(pages.as_mut().expect("connected at the start")))
}

fn client(app: &App) -> Client<'_> {
    app.global::<Client>()
}

// The way through the pages.

fn show(c: &Rc<Controller>, app: &App, place: &Place) {
    let page = match place {
        Place::Tab(0) => Page::Home,
        Place::Tab(1) => {
            library::set_visible(app, with(|pages| pages.found_id), 0, MAX_FOUND);
            Page::Search
        }
        Place::Tab(_) => {
            open_folder(app, "");
            Page::Library
        }
        Place::Folder(uri) => {
            open_folder(app, uri);
            Page::Library
        }
        Place::Collection(id) => {
            library::open(app, *id);
            show_open(app, *id);
            Page::Collection
        }
        Place::Artist(uri) => {
            load_artist(c, app, uri);
            Page::Artist
        }
        Place::Board(uri, title) => {
            boards::load(c, app, uri, title);
            Page::Board
        }
        Place::Recent => Page::Recent,
        Place::Listening => Page::Listening,
        Place::Downloads => Page::Downloads,
        Place::Settings => Page::Settings,
    };
    let motion = app.global::<crate::Motion>();
    motion.set_visits(motion.get_visits().wrapping_add(1));
    app.set_page(page);
}

/// Shows what is in a folder of playlists, or everything.
fn open_folder(app: &App, uri: &str) {
    let client = client(app);
    if client.get_folder() == uri {
        return;
    }
    let open = !client.get_folder().is_empty();
    // Coming back, the library is where it was.
    let before = client.get_library_y();
    client.set_library_y(match open {
        true if uri.is_empty() => with(|pages| std::mem::take(&mut pages.library_y)),
        _ => 0.0,
    });
    if !open {
        with(|pages| pages.library_y = before);
    }
    client.set_folder(uri.into());
    if library_shows(app) {
        show_library(app);
    }
}

/// Wide windows always have the library beside the page.
fn library_shows(app: &App) -> bool {
    app.get_wide() || app.get_page() == Page::Library
}

pub fn visit_folder(c: &Rc<Controller>, app: &App, uri: &str) {
    if app.get_wide() {
        open_folder(app, uri);
        return;
    }
    go(c, app, Place::Folder(uri.into()));
}

/// The folder is gone, so what shows it has to go, too.
pub fn leave_folder(c: &Rc<Controller>, app: &App, uri: &str) {
    if app.get_wide() && client(app).get_folder() == uri {
        open_folder(app, "");
    }
    let gone = Place::Folder(uri.into());
    let open = with(|pages| {
        let open = pages.way.last() == Some(&gone);
        let last = pages.way.len().saturating_sub(1);
        let mut row = 0;
        pages.way.retain(|place| {
            row += 1;
            *place != gone || row > last
        });
        open
    });
    if open {
        back(c, app);
    }
}

fn go(c: &Rc<Controller>, app: &App, place: Place) {
    push(place.clone());
    uncover(app);
    app.global::<crate::Motion>().set_way(1);
    show(c, app, &place);
}

/// The player lies on top of the pages of narrow windows, and of all if it is full.
pub fn uncover(app: &App) {
    let playback = app.global::<crate::Playback>();
    if playback.get_full() {
        playback.invoke_toggle_full();
    }
    if !app.get_wide() {
        playback.set_open(false);
    }
}

fn push(place: Place) {
    if let Place::Artist(uri) | Place::Folder(uri) = &place {
        crate::jump::opened(uri);
    }
    const LONGEST: usize = 50;
    with(|pages| {
        if pages.way.last() != Some(&place) {
            pages.way.push(place);
        }
        if pages.way.len() > LONGEST {
            pages.way.remove(1);
        }
    });
}

fn back(c: &Rc<Controller>, app: &App) {
    // Settings have parts, and a search.
    let preferences = app.global::<Preferences>();
    let inside = preferences.get_searching() || preferences.get_part() > 0;
    if inside && with(|pages| pages.way.last() == Some(&Place::Settings)) {
        preferences.invoke_leave();
        return;
    }
    let place = with(|pages| {
        pages.way.pop();
        // Lists may be gone by now.
        while let Some(Place::Collection(id)) = pages.way.last() {
            if library::find(*id).is_some() {
                break;
            }
            pages.way.pop();
        }
        if pages.way.is_empty() {
            pages.way.push(Place::Tab(0));
        }
        pages.way.last().cloned().expect("not empty")
    });
    if let Place::Tab(tab) = place {
        client(app).set_tab(tab);
    }
    app.global::<crate::Motion>().set_way(-1);
    show(c, app, &place);
}

/// A list was opened, by whatever way.
pub fn opened(app: &App, id: i32) {
    let client = client(app);
    client.set_finding(false);
    client.set_show_about(false);
    push(Place::Collection(id));
    uncover(app);
    show_open(app, id);
    library::when_ready(app, id, move |app| show_open(app, id));
}

/// Shows whether the opened list is in the library of the account.
fn show_open(app: &App, id: i32) {
    let Some(open) = library::find(id).filter(|_| app.get_open().id == id) else {
        return;
    };
    crate::jump::opened(&open.uri);
    let client = client(app);
    let own = account::own_playlists()
        .iter()
        .any(|own| open.uri == own.uri);
    let kind = matches!(
        open.kind.as_str(),
        "Playlist" | "Album" | "Podcast" | "Audiobook"
    );
    if client.get_editing() {
        client.set_editing(false);
    }
    client.set_open_can_save(kind && !open.uri.is_empty() && open.uri != LIKED_SONGS && !own);
    client.set_open_saved(account::is_saved(&open.uri));
    library::show_heard(id);
    crate::drama::show(app);
}

/// Opens any address, without keeping it in the library of the app.
pub fn open_uri(c: &Rc<Controller>, app: &App, uri: &str, title: &str) {
    if Kind::of(uri) == Some(Kind::Artist) {
        go(c, app, Place::Artist(uri.into()));
        return;
    }
    if boards::is_board(uri) {
        go(c, app, Place::Board(uri.into(), title.into()));
        return;
    }
    let id = visit(c, app, uri, title);
    c.open(app, id);
}

/// Whether the text is a link to a profile or a category, which is then opened.
pub fn opened_page(c: &Rc<Controller>, app: &App, text: &str) -> bool {
    let uri = normalize_uri(text.trim());
    let page = boards::is_board(&uri) && !uri.starts_with("app:");
    if page {
        open_uri(c, app, &uri, "");
    }
    page
}

/// The list with this address, which may still be loading.
pub fn visit(c: &Controller, app: &App, uri: &str, title: &str) -> i32 {
    library::by_address(uri).unwrap_or_else(|| {
        let id = c.new_id();
        library::visit(app, id, title);
        c.worker.open(id, uri.into(), usize::MAX, c.token());
        id
    })
}

pub fn open_entry(c: &Rc<Controller>, app: &App, entry: &crate::Entry) {
    let uri = entry.uri.as_str();
    // Some of those who made a song have no page.
    if uri.is_empty() && entry.id == 0 {
        return;
    }
    if with(|pages| matches!(pages.way.last(), Some(Place::Tab(1)))) {
        let known = with(|pages| {
            let rows = pages.found.rows();
            rows.into_iter().find(|row| row.entry.uri == uri)
        });
        if let Some(row) = known {
            account::searched(row.entry);
            show_searches();
        }
    }
    match Kind::of(uri) {
        Some(Kind::Episode) => {
            let show = with(|pages| {
                let mut episodes = pages.episodes.iter();
                episodes
                    .find(|episode| episode.job.uri.to_uri() == uri)
                    .map(|episode| episode.show.clone())
            });
            match show {
                Some(show) => open_uri(c, app, &show, &entry.subtitle),
                None => open_uri(c, app, uri, &entry.title),
            }
        }
        Some(Kind::Folder) => visit_folder(c, app, uri),
        _ if entry.id > 0 && library::find(entry.id).is_some() => c.open(app, entry.id),
        _ => open_uri(c, app, uri, &entry.title),
    }
}

fn play_entry(c: &Rc<Controller>, app: &App, entry: &crate::Entry) {
    let playing = app.global::<crate::Playback>();
    if playing.get_uri() == entry.uri {
        playing.invoke_toggle();
        return;
    }
    let episode = with(|pages| {
        let mut episodes = pages.episodes.iter();
        episodes
            .find(|episode| episode.job.uri.to_uri() == entry.uri.as_str())
            .cloned()
    });
    if let Some(episode) = episode {
        let details = episode.details;
        let uri = entry.uri.to_string();
        let item = Item {
            file: library::file(&uri),
            title: details.known.title,
            artist: details.known.artist.clone(),
            album: details.known.artist.clone(),
            cover_url: details.cover_url,
            duration_ms: details.duration_ms,
            uri,
            suggested: false,
            spoken: false,
        };
        let context = Context {
            uri: episode.show,
            kind: "Podcast".into(),
            title: details.known.artist,
        };
        playback::play(context, vec![item], Some(0));
        return;
    }
    if playing.get_active() && playing.get_context_uri() == entry.uri {
        playing.invoke_toggle();
        return;
    }
    if crate::drama::resume(&entry.uri) {
        return;
    }
    let id = visit(c, app, &entry.uri, &entry.title);
    library::when_ready(app, id, move |_| playback::play_list(id, None));
}

/// Adds a song or an episode to the queue.
fn enqueue(c: &Rc<Controller>, app: &App, uri: &str) {
    if let Some(item) = library::item(uri) {
        crate::menu::enqueue(app, vec![item]);
        return;
    }
    let id = visit(c, app, uri, "");
    library::when_ready(app, id, move |app| {
        if let Some((_, items)) = library::items(id) {
            crate::menu::enqueue(app, items.into_iter().map(|(_, item)| item).collect());
        }
    });
}

/// Plays a song from this place.
pub fn play_address_from(c: &Rc<Controller>, app: &App, uri: &str, title: &str, start_ms: u32) {
    let id = visit(c, app, uri, title);
    library::when_ready(app, id, move |_| playback::play_from(id, start_ms));
}

/// Plays the list with this address from its start.
pub fn play_address(c: &Rc<Controller>, app: &App, uri: &str, title: &str) {
    let id = visit(c, app, uri, title);
    library::when_ready(app, id, move |_| playback::play_list(id, None));
}

/// Everything in the own library of this app.
pub fn kept_entries() -> Vec<Entry> {
    let kept = library::kept().into_iter();
    kept.map(|(collection, added)| entry_of(&collection, added))
        .collect()
}

// Lists of entries.

/// What this app knows about lists that are in its own library.
fn kept_by_uri() -> HashMap<SharedString, crate::Collection> {
    let kept = library::kept()
        .into_iter()
        .map(|(collection, _)| collection);
    kept.map(|collection| (collection.uri.clone(), collection))
        .collect()
}

fn kind_of(collection: &crate::Collection) -> Kind {
    match collection.kind.as_str() {
        "Album" => Kind::Album,
        "Artist" => Kind::Artist,
        "Podcast" => Kind::Podcast,
        "Audiobook" => Kind::Audiobook,
        "Episode" => Kind::Episode,
        "Track" => Kind::Track,
        _ => Kind::Playlist,
    }
}

/// "Playlist • Name", as in lists.
pub fn long_note(entry: &Entry) -> String {
    match entry.subtitle.as_str() {
        "" => entry.kind.name().to_string(),
        by => format!("{} • {by}", entry.kind.name()),
    }
}

/// Only the name, as below cards. Round pictures say that it is an artist.
pub fn short_note(entry: &Entry) -> String {
    match entry.subtitle.as_str() {
        "" if entry.kind == Kind::Artist => String::new(),
        "" => entry.kind.name().to_string(),
        by => by.to_string(),
    }
}

fn to_row(
    entry: Entry,
    note: fn(&Entry) -> String,
    kept: &HashMap<SharedString, crate::Collection>,
) -> Row {
    let own = kept.get(entry.uri.as_str());
    Row {
        note: note(&entry),
        id: own.map_or(0, |own| own.id),
        saved: own.is_some_and(|own| own.done),
        busy: own.is_some_and(|own| own.busy),
        progress: own
            .filter(|own| own.busy)
            .map_or(0.0, |own| (own.progress * 100.0).round() / 100.0),
        entry,
    }
}

pub fn rows(entries: impl IntoIterator<Item = Entry>, note: fn(&Entry) -> String) -> Vec<Row> {
    let kept = kept_by_uri();
    entries
        .into_iter()
        .map(|entry| to_row(entry, note, &kept))
        .collect()
}

/// Shelves of a page with their titles.
pub type Shelves = Vec<(String, Rc<EntryModel>)>;

/// Puts shelves into a page and keeps the models of those that stay.
pub fn show_shelves(
    old: &mut Shelves,
    new: Vec<(String, &'static str, Vec<Row>)>,
) -> Option<ModelRc<Shelf>> {
    let same =
        old.len() == new.len() && old.iter().zip(&new).all(|((old, _), (new, ..))| old == new);
    let mut shelves = Vec::new();
    let mut models = Vec::new();
    for (title, style, rows) in new {
        let known = old.iter().find(|(old, _)| *old == title);
        let size = if style == "episodes" {
            covers::ROW * 2
        } else {
            covers::CARD
        };
        let model = known.map_or_else(|| EntryModel::new(size), |(_, model)| model.clone());
        model.set(rows);
        shelves.push(Shelf {
            title: title.as_str().into(),
            style: style.into(),
            entries: ModelRc::from(model.clone()),
            all: Default::default(),
        });
        models.push((title, model));
    }
    *old = models;
    (!same).then(|| ModelRc::new(VecModel::from(shelves)))
}

fn show_recent() {
    let recent = account::recent().into_iter().map(|(entry, _)| entry);
    let recent = rows(recent, long_note);
    with(|pages| pages.recent.set(recent));
}

/// The opened list as something to save.
pub fn shown_list(app: &App) -> Entry {
    let open = app.get_open();
    entry_of(&open, 0)
}

pub fn list_entry(id: i32) -> Option<Entry> {
    library::find(id).map(|list| entry_of(&list, 0))
}

/// What was played, for the history. Songs of an artist count as the artist.
pub fn played(context: &Context, cover_url: Option<String>) {
    if crate::private::active() {
        return;
    }
    let uri = context.uri.trim_end_matches(TOP);
    let Some(kind) = Kind::of(uri).filter(|_| !uri.starts_with(SEARCH)) else {
        return;
    };
    let known = library::by_address(uri).and_then(library::find);
    let known = known.map(|list| entry_of(&list, 0)).or_else(|| {
        account::read(|library| library.entries.iter().find(|e| e.uri == uri).cloned())
    });
    let known = known.or_else(|| {
        with(|pages| {
            let page = pages.artist.as_ref().filter(|page| page.uri == uri)?;
            Some(Entry {
                cover_url: page.cover_url.clone(),
                ..Default::default()
            })
        })
    });
    let known = known.unwrap_or_default();
    account::played(Entry {
        uri: uri.into(),
        kind,
        title: context.title.clone(),
        subtitle: known.subtitle,
        cover_url: known.cover_url.or(cover_url),
        added_at: 0,
    });
}

pub fn share(app: &App, uri: &str) {
    if let Some(link) = youtube::link(uri) {
        crate::sharing::pass_on(app, link);
        return;
    }
    if youtube::is(uri) {
        app.set_message("Only you have this playlist".into());
        return;
    }
    let mut parts = uri.split(':').skip(1);
    if let (Some(kind), Some(id)) = (parts.next(), parts.next()) {
        crate::sharing::pass_on(app, format!("https://open.spotify.com/{kind}/{id}"));
    }
}

fn refresh_account(c: &Rc<Controller>, app: &App, wanted: bool) {
    if app.get_signed_in() || app.global::<YouTube>().get_alone() {
        account::sync(c, app, wanted);
    }
}

/// The user wants to know about everything that is new.
pub fn refresh(c: &Rc<Controller>, app: &App) {
    with(|pages| pages.asked = false);
    refresh_account(c, app, true);
}

/// The answer about the library arrived or someone signed in.
pub fn signed_in(c: &Rc<Controller>, app: &App) {
    show_name(app);
    playback::follow_devices(c);
    crate::jam::signed_in(c, app);
    refresh_account(c, app, false);
    load_home(c, app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_models_of_shelves_that_stay() {
        let mut old = Vec::new();
        let shelf = |title: &str| (title.to_string(), "cards", vec![Row::default()]);
        assert!(show_shelves(&mut old, vec![shelf("A"), shelf("B")]).is_some());
        let first = old[1].1.clone();
        assert!(show_shelves(&mut old, vec![shelf("A"), shelf("B")]).is_none());
        assert!(show_shelves(&mut old, vec![shelf("B")]).is_some());
        assert!(Rc::ptr_eq(&first, &old[0].1));
    }
}
