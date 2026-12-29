//! The pages of phones: what they show, and the way back. UI thread only.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use spotiplayer_core::browse::{ArtistPage, Edit, Entry, Found, Kind, NewEpisode};
use spotiplayer_core::folders::{Folder, FolderEdit, Folders};
use spotiplayer_core::uri::{is_spotify_link, normalize_uri, LIKED_SONGS};
use spotiplayer_core::Job;
use spotiplayer_player::{Context, Item};

use crate::covers::{self, EntryModel, Row};
use crate::{
    account, boards, library, marks, playback, App, Client, Controller, Page, Prompt, Shelf, Wishes,
};

/// While the user types.
const SEARCH_DELAY: Duration = Duration::from_millis(350);
/// Downloads change something all the time.
const REFRESH_DELAY: Duration = Duration::from_millis(300);
const TILES: usize = 8;
const MAX_FOUND: usize = 100;
const PER_SHELF: usize = 20;
/// The names of the lists made here, so that they are not mistaken for others.
const TOP: &str = ":top";
pub const SEARCH: &str = "spotify:search";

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

/// Only the name, as below cards.
pub fn short_note(entry: &Entry) -> String {
    match entry.subtitle.as_str() {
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
        });
        models.push((title, model));
    }
    *old = models;
    (!same).then(|| ModelRc::new(VecModel::from(shelves)))
}

// Home.

fn show_home(app: &App) {
    let client = client(app);
    let podcasts = !app.global::<Wishes>().get_hide_podcasts();
    let filter = if podcasts {
        client.get_home_filter()
    } else {
        1
    };
    let recent: Vec<Entry> = account::recent()
        .into_iter()
        .map(|(entry, _)| entry)
        .filter(|entry| podcasts || entry.kind != Kind::Podcast)
        .collect();
    let saved: Vec<Entry> = account::read(|library| library.entries.clone());
    let own: Vec<Entry> = library::kept()
        .into_iter()
        .filter(|(collection, _)| !collection.failed && !collection.uri.is_empty())
        .map(|(collection, added)| entry_of(&collection, added))
        .collect();

    let mut tiles: Vec<Entry> = Vec::new();
    let mut fill = |entries: &[Entry]| {
        for entry in entries {
            let fits = filter != 1 || entry.kind != Kind::Podcast;
            if tiles.len() < TILES && fits && !tiles.iter().any(|tile| tile.uri == entry.uri) {
                tiles.push(entry.clone());
            }
        }
    };
    fill(&recent);
    fill(&own);
    fill(&saved);

    let of = |kind: Kind| -> Vec<Entry> {
        let mut found: Vec<Entry> = Vec::new();
        for entry in saved.iter().chain(&own) {
            if entry.kind == kind && !found.iter().any(|known| known.uri == entry.uri) {
                found.push(entry.clone());
            }
        }
        found.sort_by_key(|entry| std::cmp::Reverse(entry.added_at));
        found.truncate(PER_SHELF);
        found
    };
    let mut shelves: Vec<(String, &'static str, Vec<Row>)> = Vec::new();
    let mut add = |title: &str, entries: Vec<Entry>| {
        if !entries.is_empty() {
            shelves.push((title.to_string(), "cards", rows(entries, short_note)));
        }
    };
    if filter != 2 {
        let by_spotify = |entry: &Entry| entry.subtitle == "Spotify";
        let (made, lists): (Vec<_>, Vec<_>) = of(Kind::Playlist).into_iter().partition(by_spotify);
        if recent.len() > 2 {
            let music = recent.iter().filter(|entry| entry.kind != Kind::Podcast);
            add("Jump back in", music.take(PER_SHELF).cloned().collect());
        }
        add("Made for you", made);
        add("Your playlists", lists);
        add("Albums you saved", of(Kind::Album));
        if let Some((name, artists)) = with(|pages| pages.similar.clone()) {
            add(&format!("More like {name}"), artists);
        }
        add("Your artists", of(Kind::Artist));
    }
    if filter != 1 {
        add("Your audiobooks", of(Kind::Audiobook));
        add("Your shows", of(Kind::Podcast));
        let episodes = with(|pages| pages.episodes.clone());
        let episodes: Vec<Row> = episodes.iter().map(episode_row).collect();
        if !episodes.is_empty() {
            let place = if filter == 2 { 0 } else { shelves.len().min(1) };
            shelves.insert(place, ("New episodes".into(), "episodes", episodes));
        }
    }
    let dramas = crate::drama::begun();
    if !dramas.is_empty() && filter != 2 {
        shelves.insert(0, ("Continue listening".into(), "episodes", dramas));
    }
    let changed = with(|pages| {
        pages.tiles.set(rows(tiles, short_note));
        show_shelves(&mut pages.shelves, shelves)
    });
    if let Some(shelves) = changed {
        client.set_shelves(shelves);
    }
}

/// Podcasts are hidden, or shown again.
pub fn podcasts_changed(app: &App) {
    if client(app).get_filter() == "Podcast" {
        client(app).set_filter(Default::default());
    }
    client(app).set_home_filter(0);
    // The next look at Home gets their episodes.
    with(|pages| pages.asked = false);
}

fn episode_row(episode: &NewEpisode) -> Row {
    let details = &episode.details;
    let uri = episode.job.uri.to_uri();
    let heard = account::heard(&uri);
    Row {
        note: format!(
            "{} • {}",
            library::date_text(details.date),
            crate::worker::duration(details.duration_ms)
        ),
        progress: heard,
        entry: Entry {
            uri,
            kind: Kind::Episode,
            title: details.known.title.clone(),
            subtitle: details.known.artist.clone(),
            cover_url: details.cover_url.clone(),
            added_at: details.date,
        },
        ..Default::default()
    }
}

/// Gets what Home shows besides the library, once.
fn load_home(c: &Rc<Controller>, app: &App) {
    if !app.get_signed_in() || with(|pages| pages.asked) {
        return;
    }
    let podcasts = !app.global::<Wishes>().get_hide_podcasts();
    let shows: Vec<String> = account::read(|library| {
        let shows = library.entries.iter();
        let shows = shows.filter(|e| podcasts && e.kind == Kind::Podcast);
        shows.map(|show| show.uri.clone()).collect()
    });
    let artist = account::recent()
        .into_iter()
        .map(|(entry, _)| entry)
        .chain(account::read(|library| library.entries.clone()))
        .find(|entry| entry.kind == Kind::Artist);
    if shows.is_empty() && artist.is_none() {
        return;
    }
    with(|pages| pages.asked = true);
    if !shows.is_empty() {
        c.worker.ask_kept(
            format!("episodes {}", shows.join(" ")),
            Duration::from_secs(60 * 60),
            move |source| async move { source.new_episodes(&shows).await },
            |app, answer| {
                if let Ok(episodes) = answer {
                    with(|pages| pages.episodes = episodes);
                    show_home(app);
                }
            },
        );
    }
    if let Some(artist) = artist {
        c.worker.ask_kept(
            format!("artist {}", artist.uri),
            DAY,
            move |source| async move { source.artist(&artist.uri).await },
            |app, answer| {
                if let Ok(page) = answer {
                    with(|pages| pages.similar = Some((page.name, page.related)));
                    show_home(app);
                }
            },
        );
    }
}

// Your Library.

fn entry_of(collection: &crate::Collection, added_at: i64) -> Entry {
    Entry {
        uri: collection.uri.to_string(),
        kind: kind_of(collection),
        title: collection.title.to_string(),
        subtitle: collection.artist.to_string(),
        cover_url: library::cover_url(collection.id),
        added_at,
    }
}

/// How the list is sorted.
fn sort(rows: &mut [Row], order: i32, played: &HashMap<String, i64>) {
    let time = |row: &Row| {
        let played = played.get(&row.entry.uri).copied().unwrap_or(0);
        played.max(row.entry.added_at)
    };
    match order {
        1 => rows.sort_by_key(|row| std::cmp::Reverse(row.entry.added_at)),
        2 => rows.sort_by_cached_key(|row| row.entry.title.to_lowercase()),
        3 => rows.sort_by_cached_key(|row| {
            let by = row.entry.subtitle.to_lowercase();
            (by.is_empty(), by, row.entry.title.to_lowercase())
        }),
        _ => rows.sort_by_key(|row| std::cmp::Reverse(time(row))),
    }
}

fn show_library(app: &App) {
    crate::car::publish();
    let client = client(app);
    client.set_syncing(account::is_syncing());
    let (filter, query) = (client.get_filter(), client.get_library_query());
    let query = query.trim().to_lowercase();
    let (folders, folder) = (account::folders(), client.get_folder());
    let folder = folders.get(&folder);
    client.set_folder_name(folder.map_or("", |folder| &folder.name).into());
    let kept = library::kept();
    let by_uri = kept_by_uri();
    let mut all: Vec<Row> = Vec::new();
    for (collection, added) in &kept {
        if collection.uri == LIKED_SONGS {
            continue;
        }
        let entry = entry_of(collection, *added);
        let mut row = to_row(entry, long_note, &by_uri);
        // Those that failed or are still loading have no address.
        row.id = collection.id;
        if collection.busy || collection.failed || collection.loading {
            row.note = match collection.failed || collection.loading {
                true => collection.info.to_string(),
                false => collection.status.to_string(),
            };
        }
        all.push(row);
    }
    let rest = account::read(|library| library.entries.clone());
    let rest = rest
        .into_iter()
        .filter(|entry| !by_uri.contains_key(entry.uri.as_str()));
    all.extend(rest.map(|entry| to_row(entry, long_note, &by_uri)));

    let podcasts = !app.global::<Wishes>().get_hide_podcasts();
    let fits = |row: &Row| {
        if !podcasts && row.entry.kind == Kind::Podcast {
            return false;
        }
        let kind = match filter.as_str() {
            "" => true,
            "Downloaded" => kept.iter().any(|(c, _)| c.id == row.id && c.saved),
            kind => row.entry.kind.name() == kind,
        };
        let found = || {
            row.entry.title.to_lowercase().contains(&query)
                || row.entry.subtitle.to_lowercase().contains(&query)
                || (row.id > 0 && library::matches(row.id, &query))
        };
        kind && (query.is_empty() || found())
    };
    // Searching looks into all folders.
    let folded = query.is_empty() && matches!(filter.as_str(), "" | "Playlist");
    all.retain(|row| {
        let place = folders.folder_of(&row.entry.uri);
        match folder {
            Some(folder) => place == Some(&folder.uri) && (!folded || fits(row)),
            None => (!folded || place.is_none()) && fits(row),
        }
    });
    let played: HashMap<String, i64> = account::recent()
        .into_iter()
        .map(|(entry, time)| (entry.uri, time))
        .collect();
    sort(&mut all, client.get_sort(), &played);
    let pinned = marks::pinned();
    let place = |row: &Row| pinned.iter().position(|uri| *uri == row.entry.uri);

    if folded || folder.is_some() {
        let own = folder.map(|folder| folder.uri.as_str());
        let shown = folders.all.iter();
        let shown = shown.filter(|folder| folders.folder_of(&folder.uri) == own);
        let mut shown: Vec<Row> = shown.map(|folder| folder_row(&folders, folder)).collect();
        shown.append(&mut all);
        all = shown;
    }
    // What is not pinned stays in its order.
    all.sort_by_key(|row| place(row).unwrap_or(usize::MAX));
    let liked = liked_row(&by_uri);
    if folder.is_none() && (app.get_signed_in() || liked.id > 0) && fits(&liked) {
        let above = |row: &&Row| place(row) < place(&liked);
        let above = match place(&liked) {
            Some(_) => all.iter().take_while(above).count(),
            None => all.iter().take_while(|row| place(row).is_some()).count(),
        };
        all.insert(above, liked);
    }
    with(|pages| pages.library.set(all));
}

fn folder_row(folders: &Folders, folder: &Folder) -> Row {
    let lists = folders.inside.values();
    let count = lists.filter(|parent| **parent == folder.uri).count();
    Row {
        note: match count {
            1 => "Folder • 1 playlist".into(),
            count => format!("Folder • {count} playlists"),
        },
        entry: Entry {
            uri: folder.uri.clone(),
            kind: Kind::Folder,
            title: folder.name.clone(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn liked_row(kept: &HashMap<SharedString, crate::Collection>) -> Row {
    let count = account::read(|library| library.liked.len());
    let entry = Entry {
        uri: LIKED_SONGS.into(),
        kind: Kind::Playlist,
        title: "Liked Songs".into(),
        ..Default::default()
    };
    let mut row = to_row(entry, long_note, kept);
    if count > 0 {
        row.note = format!("Playlist • {count} songs");
    }
    row
}

/// Something in the library changed. Shown a little later, as there may be
/// more to come.
/// Who is signed in, as their friends know them.
fn show_name(app: &App) {
    let name = match app.get_signed_in() {
        true => account::read(|library| library.name.clone()),
        false => String::new(),
    };
    let initial = name.chars().next().map(|first| first.to_uppercase());
    let client = client(app);
    client.set_initial(initial.map_or_else(String::new, |i| i.to_string()).into());
    client.set_name(name.into());
}

pub fn library_changed(app: &App) {
    let first = PAGES.with_borrow_mut(|pages| {
        let Some(pages) = pages else { return false };
        !std::mem::replace(&mut pages.refreshing, true)
    });
    if !first {
        return;
    }
    let weak = app.as_weak();
    Timer::single_shot(REFRESH_DELAY, move || {
        with(|pages| pages.refreshing = false);
        let Some(app) = weak.upgrade() else { return };
        client(&app).set_syncing(account::is_syncing());
        show_name(&app);
        show_open(&app, app.get_open().id);
        playback::show_liked(&app);
        if library_shows(&app) {
            show_library(&app);
        }
        match app.get_page() {
            Page::Home => show_home(&app),
            Page::Artist => show_followed(&app),
            _ => {}
        }
    });
}

fn show_recent() {
    let recent = account::recent().into_iter().map(|(entry, _)| entry);
    let recent = rows(recent, long_note);
    with(|pages| pages.recent.set(recent));
}

// Search.

fn show_searches() {
    let searches = rows(account::searches(), long_note);
    with(|pages| pages.searches.set(searches));
}

fn search(c: &Rc<Controller>, app: &App, text: &str) {
    let text = text.trim().to_string();
    let client = client(app);
    if text.split_whitespace().any(is_spotify_link) {
        client.set_query(Default::default());
        c.add_links(app, &text);
        return;
    }
    let number = with(|pages| {
        pages.search += 1;
        pages.typing.stop();
        pages.search
    });
    client.set_search_note(Default::default());
    if text.is_empty() {
        client.set_searching(false);
        show_found(app, (0, 0), "", Found::default());
        return;
    }
    client.set_searching(true);
    // The own library is there at once.
    with(|pages| pages.hits = Found::default());
    show_hits(app);
    // Ids can only be given out here. Spotify sends no more than this.
    let ids = (c.new_id(), c.worker.reserve(MAX_FOUND));
    let worker = c.worker.handle();
    let ask = move || {
        let (asked, query) = (text.clone(), text.clone());
        worker.ask(
            move |source| async move { source.search(&asked).await },
            move |app, answer| {
                if with(|pages| pages.search) != number {
                    return;
                }
                let client = app.global::<Client>();
                client.set_searching(false);
                match answer {
                    Ok(found) => {
                        let none = found.tracks.is_empty();
                        show_found(app, ids, &query, found);
                        if none && with(|pages| pages.found.row_count()) == 0 {
                            client.set_search_note(format!("Nothing found for \"{query}\"").into());
                        }
                    }
                    Err(e) => client.set_search_note(e.into()),
                }
            },
        );
    };
    with(|pages| pages.typing.start(TimerMode::SingleShot, SEARCH_DELAY, ask));
}

/// `ids` are for the list with the tracks and for the first of them.
fn show_found(app: &App, ids: (i32, i32), query: &str, mut found: Found) {
    let playing = app.global::<crate::Playback>().get_context_uri();
    let old = with(|pages| std::mem::take(&mut pages.found_id));
    if library::find(old).is_some_and(|list| list.uri != playing) {
        library::remove(app, old);
    }
    let tracks = std::mem::take(&mut found.tracks);
    with(|pages| pages.hits = found);
    if tracks.is_empty() {
        client(app).set_found_tracks(ModelRc::default());
    } else {
        let (id, first) = ids;
        let (jobs, details): (Vec<(i32, Job)>, Vec<_>) = tracks
            .into_iter()
            .take(MAX_FOUND)
            .zip(first..)
            .map(|((job, details), track)| ((track, job), (track, details)))
            .unzip();
        library::visit(app, id, query);
        let uri = format!("{SEARCH}:{query}");
        library::fill(app, id, "Search", query, &uri, jobs);
        library::set_details(app, id, details);
        with(|pages| pages.found_id = id);
        client(app).set_found_tracks(library::model(id));
        library::set_visible(app, id, 0, MAX_FOUND);
    }
    show_hits(app);
}

/// The artists, albums and lists that fit what the user is looking for.
fn show_hits(app: &App) {
    const FIRST: usize = 3;
    let client = client(app);
    let query = client.get_query().trim().to_lowercase();
    let hits = with(|pages| pages.hits.clone());
    let own = account::read(|library| library.entries.clone())
        .into_iter()
        .chain(
            library::kept()
                .into_iter()
                .map(|(collection, added)| entry_of(&collection, added)),
        )
        .filter(|entry| !query.is_empty() && entry.title.to_lowercase().contains(&query));
    let mut lists: Vec<Entry> = Vec::new();
    for entry in own {
        let list = matches!(entry.kind, Kind::Playlist | Kind::Podcast | Kind::Audiobook);
        if list && !entry.uri.is_empty() && !lists.iter().any(|known| known.uri == entry.uri) {
            lists.push(entry);
        }
    }
    let first = |entries: Vec<Entry>| entries.into_iter().take(FIRST);
    let entries: Vec<Entry> = match client.get_search_filter() {
        0 => first(hits.artists)
            .take(2)
            .chain(first(lists))
            .chain(first(hits.albums).take(2))
            .collect(),
        2 => hits.artists,
        3 => hits.albums,
        4 => lists,
        _ => Vec::new(),
    };
    let entries = rows(entries, long_note);
    with(|pages| pages.found.set(entries));
}

// Artists.

/// How long what an artist made is taken as known.
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn load_artist(c: &Rc<Controller>, app: &App, uri: &str) {
    let client = client(app);
    let list = client.get_artist_list();
    let same = client.get_artist_uri() == uri && client.get_artist_note().is_empty();
    if same && library::find(list).is_some() {
        library::set_visible(app, list, 0, 16);
        show_followed(app);
        return;
    }
    let known = account::read(|library| {
        let mut entries = library.entries.iter();
        entries.find(|entry| entry.uri == uri).cloned()
    });
    client.set_artist_uri(uri.into());
    client.set_artist(known.map(|entry| entry.title).unwrap_or_default().into());
    client.set_artist_cover(Image::default());
    client.set_artist_tint(slint::Color::from_rgb_u8(0x33, 0x33, 0x33));
    client.set_artist_about(Default::default());
    client.set_artist_note(Default::default());
    client.set_artist_loading(true);
    client.set_artist_tracks(ModelRc::default());
    client.set_artist_shelves(ModelRc::default());
    client.set_artist_list(0);
    with(|pages| {
        pages.artist = None;
        pages.artist_shelves.clear();
    });
    show_followed(app);
    let id = c.new_id();
    // Popular songs are at most ten.
    let first = c.worker.reserve(32);
    let (asked, wanted) = (uri.to_string(), uri.to_string());
    let shared = c.worker.handle();
    c.worker.ask_kept(
        format!("artist {asked}"),
        DAY,
        move |source| async move { source.artist(&asked).await },
        move |app, answer| {
            let client = app.global::<Client>();
            if client.get_artist_uri() != wanted {
                return;
            }
            client.set_artist_loading(false);
            let page = match answer {
                Ok(page) => page,
                Err(e) => {
                    client.set_artist_note(e.into());
                    return;
                }
            };
            client.set_artist(page.name.as_str().into());
            client.set_artist_about(page.about.as_str().into());
            // The second time, something is new.
            let again = library::find(id).is_some();
            let first = if again { first + 16 } else { first };
            let jobs: Vec<(i32, Job)> = (first..).zip(page.popular.iter().cloned()).collect();
            if !again {
                library::visit(app, id, &page.name);
            }
            let list = format!("{wanted}{TOP}");
            library::fill(app, id, "Artist", &page.name, &list, jobs.clone());
            client.set_artist_list(id);
            client.set_artist_tracks(library::model(id));
            library::set_visible(app, id, 0, 16);
            shared.load_details(id, jobs);
            let shelves = [
                ("Albums", &page.albums),
                ("Singles and EPs", &page.singles),
                ("Fans also like", &page.related),
            ];
            let year = |entry: &Entry| entry.kind.name().to_string();
            let shelves = shelves
                .into_iter()
                .filter(|(_, entries)| !entries.is_empty())
                .map(|(title, entries)| {
                    let mut rows = rows(entries.iter().cloned(), year);
                    for row in &mut rows {
                        if let Some(note) = crate::drama::note(&row.entry, &page.name) {
                            row.note = note;
                        }
                    }
                    (title.to_string(), "cards", rows)
                })
                .collect();
            let shelves = with(|pages| show_shelves(&mut pages.artist_shelves, shelves));
            client.set_artist_shelves(shelves.unwrap_or_default());
            if let Some(url) = page.cover_url.clone() {
                let wanted = wanted.clone();
                shared.load_image(url, covers::WIDE, move |app, art| {
                    let client = app.global::<Client>();
                    if let Some(art) = art.filter(|_| client.get_artist_uri() == wanted) {
                        client.set_artist_tint(art.tint);
                        client.set_artist_cover(Image::from_rgb8(art.pixels));
                    }
                });
            }
            with(|pages| pages.artist = Some(page));
        },
    );
}

fn show_followed(app: &App) {
    let client = client(app);
    client.set_artist_followed(account::is_saved(&client.get_artist_uri()));
}

/// The artist of the page as something to save.
pub fn shown_artist(app: &App) -> Entry {
    let client = client(app);
    let cover_url = with(|pages| pages.artist.as_ref().and_then(|a| a.cover_url.clone()));
    Entry {
        uri: client.get_artist_uri().into(),
        kind: Kind::Artist,
        title: client.get_artist().into(),
        cover_url,
        ..Default::default()
    }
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

// Playlists.

/// Asks for a name and does something with it.
pub fn ask_name(
    app: &App,
    title: &str,
    action: &str,
    text: &str,
    done: impl Fn(&App, String) + 'static,
) {
    ask_text(app, title, action, "Name", done);
    app.global::<Prompt>().set_text(text.into());
}

/// `hint` is shown while nothing is written.
pub fn ask_text(
    app: &App,
    title: &str,
    action: &str,
    hint: &str,
    done: impl Fn(&App, String) + 'static,
) {
    let prompt = app.global::<Prompt>();
    prompt.set_title(title.into());
    prompt.set_action(action.into());
    prompt.set_placeholder(hint.into());
    prompt.set_text(Default::default());
    let weak = app.as_weak();
    prompt.on_done(move |text| {
        if let Some(app) = weak.upgrade() {
            done(&app, text.trim().to_string());
        }
    });
    prompt.set_open(true);
}

/// Creates a folder, maybe with a playlist in it.
pub fn create_folder(c: &Rc<Controller>, app: &App, with: Option<String>) {
    let c = c.clone();
    ask_name(app, "New folder", "Create", "", move |app, name| {
        let folder = Folder::new(&name);
        app.set_notice(format!("Created {name}").into());
        crate::look::play(crate::Feel::Done);
        let with = with.clone();
        account::edit_folders(&c, app, FolderEdit::Create { folder, with });
    });
}

/// Creates a playlist, maybe with songs.
pub fn create_playlist(c: &Rc<Controller>, app: &App, songs: Vec<String>) {
    let c = c.clone();
    let title = if songs.is_empty() {
        "Give your playlist a name"
    } else {
        "New playlist"
    };
    ask_name(app, title, "Create", "My playlist", move |app, name| {
        let (title, songs) = (name.clone(), songs.clone());
        let open = songs.is_empty();
        app.set_notice(format!("Creating {name}…").into());
        c.worker.ask(
            move |source| async move {
                let uri = source.create_playlist(&name).await?;
                if !songs.is_empty() {
                    source.edit_playlist(&uri, &Edit::Add(songs)).await?;
                }
                Ok(uri)
            },
            move |app, answer| match answer {
                Ok(uri) => {
                    account::put_playlist(&uri, &title);
                    app.set_notice(format!("Created {title}").into());
                    crate::look::play(crate::Feel::Done);
                    library_changed(app);
                    if open {
                        let entry = crate::Entry {
                            uri: uri.into(),
                            title: title.into(),
                            ..Default::default()
                        };
                        app.global::<Client>().invoke_open(entry);
                    }
                }
                Err(e) => {
                    app.set_notice(Default::default());
                    app.set_message(e.into());
                }
            },
        );
    });
}

pub fn add_to_playlist(c: &Rc<Controller>, app: &App, list: &str, title: &str, songs: Vec<String>) {
    let (uri, title) = (list.to_string(), title.to_string());
    app.set_notice(format!("Added to {title}").into());
    crate::look::play(crate::Feel::Done);
    let edited = uri.clone();
    let shared = c.worker.handle();
    c.worker.ask(
        move |source| async move { source.edit_playlist(&edited, &Edit::Add(songs)).await },
        move |app, answer| match answer {
            // What is shown of it is not up to date any more.
            Ok(()) => library::outdated(app, &uri, |id| shared.update_quietly(id, uri.clone())),
            Err(e) => {
                app.set_notice(Default::default());
                app.set_message(e.into());
            }
        },
    );
}

/// Changes the songs of a playlist. What is shown has changed already.
pub fn edit_playlist(c: &Rc<Controller>, id: i32, edit: Edit) {
    let Some(uri) = library::find(id).map(|list| list.uri.to_string()) else {
        return;
    };
    let shared = c.worker.handle();
    c.worker.ask(
        move |source| async move { source.edit_playlist(&uri, &edit).await },
        move |app, answer| {
            if let Err(e) = answer {
                app.set_message(e.into());
                if let Some(list) = library::find(id) {
                    shared.update_quietly(id, list.uri.to_string());
                }
            }
        },
    );
}

/// Takes songs out of a playlist that are in it more than once.
pub fn tidy(c: &Rc<Controller>, app: &App, id: i32) {
    let Some(list) = library::find(id) else {
        return;
    };
    let (uri, shared) = (list.uri.to_string(), c.worker.handle());
    app.set_notice("Removing duplicates…".into());
    let asked = uri.clone();
    c.worker.ask(
        move |source| async move { source.edit_playlist(&asked, &Edit::Tidy).await },
        move |app, answer| match answer {
            Ok(()) => {
                library::drop_doubles(app, id);
                app.set_notice("Every song is there only once now".into());
                shared.update_quietly(id, uri);
            }
            Err(e) => app.set_message(e.into()),
        },
    );
}

pub fn share(app: &App, uri: &str) {
    let mut parts = uri.split(':').skip(1);
    if let (Some(kind), Some(id)) = (parts.next(), parts.next()) {
        crate::sharing::pass_on(app, format!("https://open.spotify.com/{kind}/{id}"));
    }
}

pub fn connect(app: &App, c: &Rc<Controller>) {
    let pages = Pages {
        way: vec![Place::Tab(0)],
        tiles: EntryModel::new(covers::ROW),
        library: EntryModel::new(covers::CARD / 2),
        found: EntryModel::new(covers::ROW),
        searches: EntryModel::new(covers::ROW),
        recent: EntryModel::new(covers::CARD / 2),
        shelves: Vec::new(),
        artist_shelves: Vec::new(),
        asked: false,
        episodes: Vec::new(),
        similar: None,
        typing: Timer::default(),
        search: 0,
        found_id: 0,
        hits: Found::default(),
        artist: None,
        refreshing: false,
        library_y: 0.0,
    };
    let client = client(app);
    client.set_tiles(ModelRc::from(pages.tiles.clone()));
    client.set_library(ModelRc::from(pages.library.clone()));
    client.set_found(ModelRc::from(pages.found.clone()));
    client.set_searches(ModelRc::from(pages.searches.clone()));
    client.set_recent(ModelRc::from(pages.recent.clone()));
    PAGES.set(Some(pages));
    show_searches();
    let shared = c.worker.handle();
    covers::on_load(move |url, size| {
        shared.load_image(url.clone(), size, move |_, art| {
            covers::loaded(url, size, art)
        });
    });

    let board = app.global::<crate::Board>();
    let (shared, weak) = (c.clone(), app.as_weak());
    board.on_load_categories(move || {
        if let Some(app) = weak.upgrade() {
            boards::load_categories(&shared, &app);
        }
    });
    let (shared, weak) = (c.clone(), app.as_weak());
    board.on_act(move |action| {
        if let Some(app) = weak.upgrade() {
            boards::chosen(&shared, &app, &action);
        }
    });

    macro_rules! on {
        ($setter:ident, |$c:ident, $app:ident $(, $arg:ident)*| $body:expr) => {{
            let $c = c.clone();
            client.$setter(move |$($arg),*| {
                let Some($app) = $c.app.upgrade() else { return };
                let _ = &$app;
                $body;
            });
        }};
    }
    on!(on_open, |c, app, entry| open_entry(&c, &app, &entry));
    on!(on_play, |c, app, entry| play_entry(&c, &app, &entry));
    on!(on_menu, |c, app, entry| crate::menu::entry_menu(
        &app, &entry
    ));
    on!(on_back, |c, app| back(&c, &app));
    on!(on_close_folder, |c, app| match app.get_wide() {
        true => open_folder(&app, ""),
        false => back(&c, &app),
    });
    on!(on_change_cover, |c, app, uri| crate::menu::change_cover(
        &c, &uri
    ));
    on!(on_visit, |c, app, page| {
        let place = match page {
            Page::Recent => Place::Recent,
            Page::Listening => Place::Listening,
            Page::Downloads => Place::Downloads,
            Page::Settings => Place::Settings,
            _ => Place::Tab(0),
        };
        go(&c, &app, place)
    });
    on!(on_switch_tab, |c, app, tab| {
        covers::retry();
        with(|pages| pages.way = vec![Place::Tab(tab)]);
        app.global::<Client>().set_tab(tab);
        show(&c, &app, &Place::Tab(tab))
    });
    on!(on_show_home, |c, app| {
        show_home(&app);
        signed_in(&c, &app);
        load_home(&c, &app)
    });
    on!(on_show_library, |c, app| {
        show_library(&app);
        refresh_account(&c, &app, false)
    });
    on!(on_show_recent, |c, app| show_recent());
    on!(on_open_page, |c, app, uri| {
        let own = uri.is_empty().then(boards::own_profile);
        let uri = own.unwrap_or(uri.into());
        // Not known before the first look at the account.
        if !uri.is_empty() {
            open_uri(&c, &app, &uri, "")
        }
    });
    on!(on_start_blend, |c, app| crate::sharing::blend(&c, &app));
    on!(on_toggle_private, |c, app| crate::private::toggle(&app));
    on!(on_show_drawer, |c, app| crate::private::show(&app));
    on!(on_refresh, |c, app| {
        if app.get_signed_in() {
            refresh_account(&c, &app, true)
        } else {
            app.invoke_login()
        }
    });
    on!(on_search, |c, app, text| search(&c, &app, &text));
    on!(on_filter_search, |c, app, filter| {
        app.global::<Client>().set_search_filter(filter);
        show_hits(&app)
    });
    on!(on_forget_searches, |c, app| {
        account::forget_searches();
        show_searches()
    });
    on!(on_follow_artist, |c, app| {
        let artist = shown_artist(&app);
        let saved = account::is_saved(&artist.uri);
        account::set_saved(&c, &app, &artist, !saved);
        show_followed(&app)
    });
    on!(on_artist_menu, |c, app| crate::menu::artist_menu(&app));
    on!(on_save_open, |c, app| {
        let list = shown_list(&app);
        let saved = account::is_saved(&list.uri);
        account::set_saved(&c, &app, &list, !saved);
        show_open(&app, app.get_open().id)
    });
    on!(on_share_open, |c, app| share(&app, &app.get_open().uri));
    on!(on_open_artist_of, |c, app, id| {
        let artist = library::first_track(id)
            .and_then(|uri| library::links(&uri))
            .and_then(|links| links.artists.into_iter().next());
        if let Some(artist) = artist {
            open_uri(&c, &app, &artist.uri, &artist.name)
        }
    });
    on!(on_new_playlist, |c, app| create_playlist(
        &c,
        &app,
        Vec::new()
    ));
    on!(on_new_folder, |c, app| create_folder(&c, &app, None));
    on!(on_start_jam, |c, app| crate::jam::show(&c, &app));
    crate::jam::connect(app, c);
    on!(on_folder_menu, |c, app| {
        let uri = app.global::<Client>().get_folder();
        crate::menu::folder_menu(&app, &uri)
    });
    on!(on_paste_link, |c, app| {
        let c2 = c.clone();
        ask_name(&app, "Add a Spotify link", "Add", "", move |app, text| {
            c2.add_links(app, &text)
        });
        app.global::<Prompt>()
            .set_placeholder("https://open.spotify.com/…".into())
    });
    on!(on_sort_open, |c, app| crate::menu::sort_menu(
        &app,
        app.get_open().id
    ));
    on!(on_enqueue, |c, app, uri| enqueue(&c, &app, &uri));
    on!(on_find_tracks, |c, app, text| library::filter(&app, &text));
    on!(on_move_track, |c, app, from, to| {
        let id = app.get_open().id;
        if let Some(uri) = library::move_track(id, from as usize, to as usize) {
            let (from, to) = (from as usize, to as usize);
            edit_playlist(&c, id, Edit::Move { from, to, uri })
        }
    });
}

fn refresh_account(c: &Rc<Controller>, app: &App, wanted: bool) {
    if app.get_signed_in() {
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

    fn row(title: &str, by: &str, added_at: i64) -> Row {
        Row {
            entry: Entry {
                uri: title.into(),
                title: title.into(),
                subtitle: by.into(),
                added_at,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn sorts_the_library() {
        let played = HashMap::from([("b".to_string(), 50)]);
        let sorted = |order| {
            let mut rows = vec![row("a", "", 10), row("C", "Zoe", 30), row("b", "ann", 20)];
            sort(&mut rows, order, &played);
            let titles: Vec<String> = rows.into_iter().map(|row| row.entry.title).collect();
            titles.concat()
        };
        assert_eq!(sorted(0), "bCa");
        assert_eq!(sorted(1), "Cba");
        assert_eq!(sorted(2), "abC");
        assert_eq!(sorted(3), "bCa");
    }

    #[test]
    fn keeps_the_models_of_shelves_that_stay() {
        let mut old = Vec::new();
        let shelf = |title: &str| (title.to_string(), "cards", vec![row("x", "", 0)]);
        assert!(show_shelves(&mut old, vec![shelf("A"), shelf("B")]).is_some());
        let first = old[1].1.clone();
        assert!(show_shelves(&mut old, vec![shelf("A"), shelf("B")]).is_none());
        assert!(show_shelves(&mut old, vec![shelf("B")]).is_some());
        assert!(Rc::ptr_eq(&first, &old[0].1));
    }
}
