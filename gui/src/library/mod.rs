//! The collections and tracks on screen. UI thread only.

mod covers;
mod merge;
mod overview;
mod saved;
mod selection;
mod sizes;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;

use slint::{Color, Model, ModelRc, SharedString, VecModel};
use spotiplayer_core::local::is_local;
use spotiplayer_core::playlist::Entry;
use spotiplayer_core::{Details, FormatPreference, Job, Known, Offer, Quality};

use crate::store::Links;
use crate::{App, Collection, Track, TrackState};

pub use covers::{look_again, on_covers, set_visible, show_cover};
pub use merge::{
    doubles, drop_doubles, followed, found_new, growing, merge, on_new, outdated, set_follow,
};
pub use overview::refresh;
pub use saved::{restore, save, show_kept, to_keep, CoverOf};
pub use selection::{select_all, selected, set_selecting, toggle_selected};
pub use sizes::{needed, set_choice, set_offer, size_text};

use covers::{request_covers, CoverLoader};
use merge::NewTracks;
use saved::{mark_earlier, touch};
use sizes::{estimate, show_total};

/// Shown until a cover provides a colour.
pub const DEFAULT_TINT: Color = Color::from_rgb_u8(0x53, 0x53, 0x53);

#[derive(Default)]
struct Library {
    /// Newest first.
    collections: Rc<VecModel<Collection>>,
    /// Opened to look at and to play, but not kept.
    visitors: Rc<VecModel<Collection>>,
    /// When a collection was added, in seconds since 1970.
    added: HashMap<i32, i64>,
    /// Where tracks come from, by their address.
    links: HashMap<SharedString, Links>,
    /// What to do once a collection is there.
    waiting: HashMap<i32, WhenReady>,
    tracks: HashMap<i32, Rc<VecModel<Track>>>,
    /// Which collection a track belongs to.
    owners: HashMap<i32, i32>,
    /// What is known about the size of a track.
    offers: HashMap<i32, Offer>,
    /// What the names of the files depend on.
    known: HashMap<i32, Known>,
    choice: (FormatPreference, Quality),
    jobs: HashMap<i32, Job>,
    cover_urls: HashMap<i32, String>,
    /// The covers of tracks that are shown or loading, oldest first.
    covers: VecDeque<i32>,
    /// The collection on screen with its first and last visible row.
    visible: (i32, usize, usize),
    /// Address and cover of each collection that was looked up.
    sources: HashMap<i32, (String, Option<String>)>,
    /// The files of downloaded tracks by their address, also those that are
    /// in several lists.
    files: HashMap<SharedString, SharedString>,
    /// Where to find the names of a track by its address.
    by_uri: HashMap<SharedString, i32>,
    /// Downloaded before, so not part of the current progress.
    earlier: HashSet<i32>,
    /// Where the library is kept; `None` is nowhere.
    path: Option<PathBuf>,
    /// There are changes to save.
    changed: bool,
    /// Called with a playlist when its downloads have ended.
    on_playlist: Option<Rc<dyn Fn(i32)>>,
    /// Called when nothing is left to download.
    on_finished: Option<Rc<dyn Fn()>>,
    /// Called with a collection and its new tracks.
    on_new: Option<NewTracks>,
    /// Called with the addresses of covers to load.
    on_covers: Option<CoverLoader>,
}

type WhenReady = Box<dyn FnOnce(&App)>;

thread_local! {
    // Updates arrive as `Send` closures on the UI thread, which cannot carry
    // the models themselves.
    static LIBRARY: RefCell<Library> = RefCell::default();
}

fn collections() -> Rc<VecModel<Collection>> {
    LIBRARY.with_borrow(|library| library.collections.clone())
}

/// All that is kept, and what was only opened.
fn lists() -> [Rc<VecModel<Collection>>; 2] {
    LIBRARY.with_borrow(|library| [library.collections.clone(), library.visitors.clone()])
}

fn now() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs() as i64)
}

/// The row of a track. Rows of a list are numbered in a row most of the time,
/// so the first guess is right even for long lists.
fn row_of(model: &VecModel<Track>, track_id: i32) -> Option<(usize, Track)> {
    let first = model.row_data(0)?.id;
    let guess = usize::try_from(track_id - first).ok();
    let hit = guess
        .and_then(|row| Some((row, model.row_data(row)?)))
        .filter(|(_, track)| track.id == track_id);
    hit.or_else(|| model.iter().enumerate().find(|(_, t)| t.id == track_id))
}

fn tracks_of(id: i32) -> Option<Rc<VecModel<Track>>> {
    LIBRARY.with_borrow(|library| library.tracks.get(&id).cloned())
}

pub fn owner_of(track_id: i32) -> Option<i32> {
    LIBRARY.with_borrow(|library| library.owners.get(&track_id).copied())
}

pub fn set_jobs(jobs: Vec<(i32, Job)>) {
    LIBRARY.with_borrow_mut(|library| library.jobs.extend(jobs));
}

/// The first tracks of a list.
pub fn first(id: i32, count: usize) -> Vec<i32> {
    let model = tracks_of(id);
    let ids = model.iter().flat_map(|model| model.iter());
    ids.take(count).map(|track| track.id).collect()
}

pub fn job(track_id: i32) -> Option<Job> {
    LIBRARY.with_borrow(|library| library.jobs.get(&track_id).cloned())
}

pub fn set_cover_url(track_id: i32, url: String) {
    LIBRARY.with_borrow_mut(|library| library.cover_urls.insert(track_id, url));
}

/// Notes what a collection is. An earlier one with the same address is
/// replaced; what it already downloaded stays marked.
pub fn set_source(app: &App, id: i32, uri: &str, cover_url: Option<String>) {
    let old: Vec<i32> = LIBRARY.with_borrow_mut(|library| {
        library.sources.insert(id, (uri.to_string(), cover_url));
        let same = library.sources.iter().filter(|(_, source)| source.0 == uri);
        same.map(|(old, _)| *old).filter(|old| *old != id).collect()
    });
    update(app, id, |c| c.uri = uri.into());
    let kept = is_kept(id);
    for old in old {
        // Running downloads still need their rows, and what is only looked at
        // replaces nothing.
        if find(old).is_none_or(|c| c.busy) || (!kept && is_kept(old)) {
            continue;
        }
        let uri_of = |track: &Track| job(track.id).map(|job| job.uri);
        let mut done: Vec<Track> = tracks_of(old)
            .iter()
            .flat_map(|model| model.iter())
            .filter(|track| track.state == TrackState::Done)
            .collect();
        for track in tracks_of(id).iter().flat_map(|model| model.iter()) {
            let uri = uri_of(&track);
            let found = done.iter().position(|d| uri.is_some() && uri_of(d) == uri);
            if let Some(index) = found {
                let known = done.swap_remove(index);
                mark_earlier(track.id);
                update_track(app, track.id, |track| {
                    track.state = TrackState::Done;
                    track.progress = 1.0;
                    track.detail = known.detail;
                    track.file = known.file;
                });
            }
        }
        remove(app, old);
    }
    touch();
    let ready = LIBRARY.with_borrow_mut(|library| library.waiting.remove(&id));
    if let Some(ready) = ready {
        ready(app);
    }
}

pub fn is_kept(id: i32) -> bool {
    collections().iter().any(|c| c.id == id)
}

/// Runs `then` when the tracks of a collection are known, which may be now.
pub fn when_ready(app: &App, id: i32, then: impl FnOnce(&App) + 'static) {
    if find(id).is_some_and(|c| c.loading) {
        LIBRARY.with_borrow_mut(|library| library.waiting.insert(id, Box::new(then)));
    } else {
        then(app);
    }
}

/// How far the episodes of this list were listened to.
pub fn show_heard(id: i32) {
    let spoken = |list: &Collection| matches!(list.kind.as_str(), "Podcast" | "Audiobook");
    let story = |list: &Collection| list.kind == "Album";
    let Some(list) = find(id).filter(|list| spoken(list) || story(list)) else {
        return;
    };
    let Some(model) = tracks_of(id) else { return };
    let told = story(&list) && crate::drama::is(&list.uri, &list.artist);
    for (row, mut track) in model.iter().enumerate() {
        let heard = match story(&list) {
            true if told => crate::drama::heard(&list.uri, &track.uri),
            true => 0.0,
            false => crate::account::heard(&track.uri),
        };
        if track.heard != heard {
            track.heard = heard;
            model.set_row_data(row, track);
        }
    }
}

/// The collection with this address, preferably one that is kept.
pub fn by_address(uri: &str) -> Option<i32> {
    lists()
        .iter()
        .find_map(|model| model.iter().find(|c| c.uri == uri && !c.failed))
        .map(|c| c.id)
}

pub fn cover_url(id: i32) -> Option<String> {
    LIBRARY.with_borrow(|library| library.sources.get(&id)?.1.clone())
}

pub fn links(uri: &str) -> Option<Links> {
    LIBRARY.with_borrow(|library| library.links.get(uri).cloned())
}

/// The kept collections with the time they were added.
pub fn kept() -> Vec<(Collection, i64)> {
    let time = |id| LIBRARY.with_borrow(|library| library.added.get(&id).copied().unwrap_or(0));
    collections()
        .iter()
        .map(|c| (c.clone(), time(c.id)))
        .collect()
}

/// Shows a collection without keeping it. Old ones nobody uses go.
pub fn visit(app: &App, id: i32, title: &str) {
    use slint::ComponentHandle;
    const MAX_VISITORS: usize = 24;
    let visitors = lists()[1].clone();
    let playing = app.global::<crate::Playback>().get_context_uri();
    let open = app.get_open().id;
    let old: Vec<i32> = visitors
        .iter()
        .skip(MAX_VISITORS)
        .filter(|c| c.id != open && c.uri != playing)
        .map(|c| c.id)
        .collect();
    old.into_iter().for_each(|id| remove(app, id));
    LIBRARY.with_borrow_mut(|library| library.tracks.insert(id, Rc::default()));
    visitors.insert(0, new_collection(id, title));
}

/// Fills a list that was put together here.
pub fn fill(app: &App, id: i32, kind: &str, title: &str, uri: &str, jobs: Vec<(i32, Job)>) {
    let rows = (1..).zip(&jobs);
    let rows = rows
        .map(|(number, (id, job))| placeholder(*id, number, job))
        .collect();
    set_jobs(jobs);
    set_tracks(app, id, rows);
    update(app, id, |c| {
        c.kind = kind.into();
        c.title = title.into();
        c.info = Default::default();
        c.loading = false;
    });
    set_source(app, id, uri, None);
}

pub fn model(id: i32) -> ModelRc<Track> {
    tracks_of(id).map(ModelRc::from).unwrap_or_default()
}

/// The tracks as they are shown, which may be sorted.
fn view(id: i32) -> ModelRc<Track> {
    let order = find(id).map(|list| crate::tempo::order_of(&list.uri));
    match order.unwrap_or_default() {
        crate::tempo::Order::Own => model(id),
        order => {
            let tracks = model(id);
            let sorting = order.of(tracks.iter());
            ModelRc::new(slint::SortModel::new(tracks, move |a, b| {
                sorting.compare(a, b)
            }))
        }
    }
}

/// Shows a list in its new order.
pub fn sorted(app: &App, id: i32) {
    let (Some(list), Some(tracks)) = (find(id), tracks_of(id)) else {
        return;
    };
    let order = crate::tempo::order_of(&list.uri);
    let filled = tracks.iter().map(|mut track| {
        crate::tempo::fill(order, &mut track);
        track
    });
    let filled: Vec<Track> = filled.collect();
    tracks.set_vec(filled);
    if app.get_open().id == id {
        // What the user searches in it stays.
        filter(app, &FILTER.with_borrow(|text| text.clone()));
        set_visible(app, id, 0, 20);
    }
}

pub fn uris(id: i32) -> Vec<String> {
    let tracks = tracks_of(id).into_iter();
    let uris =
        tracks.flat_map(|tracks| tracks.iter().map(|t| t.uri.to_string()).collect::<Vec<_>>());
    uris.collect()
}

pub fn first_track(id: i32) -> Option<String> {
    Some(tracks_of(id)?.row_data(0)?.uri.into())
}

/// The download of a track, or the tone that stands for it.
pub fn file(uri: &str) -> Option<String> {
    let file = LIBRARY.with_borrow(|library| library.files.get(uri).map(SharedString::to_string));
    file.or_else(|| without_download(uri))
}

/// What the player opens for a track that does not come from Spotify.
fn without_download(uri: &str) -> Option<String> {
    let youtube = spotiplayer_core::youtube::track_id(uri).map(|_| uri.to_string());
    youtube.or_else(|| crate::demo::file(uri))
}

thread_local! {
    /// What the user searches in the opened list.
    static FILTER: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Only shows the tracks of the opened list that contain the text.
pub fn filter(app: &App, text: &str) {
    let id = app.get_open().id;
    let text = text.trim().to_lowercase();
    FILTER.set(text.clone());
    if text.is_empty() {
        app.set_tracks(view(id));
        return;
    }
    let found = move |track: &Track| {
        [&track.title, &track.artist, &track.album]
            .iter()
            .any(|part| part.to_lowercase().contains(&text))
    };
    app.set_tracks(ModelRc::new(slint::FilterModel::new(view(id), found)));
    set_visible(app, id, 0, 20);
}

fn renumber(model: &VecModel<Track>) {
    for (row, mut track) in model.iter().enumerate() {
        if track.number != row as i32 + 1 {
            track.number = row as i32 + 1;
            model.set_row_data(row, track);
        }
    }
}

/// Moves a track of a list and returns its address.
pub fn move_track(id: i32, from: usize, to: usize) -> Option<String> {
    let model = tracks_of(id)?;
    if from == to || to >= model.row_count() {
        return None;
    }
    let track = model.row_data(from)?;
    model.remove(from);
    model.insert(to, track.clone());
    renumber(&model);
    touch();
    Some(track.uri.into())
}

/// Takes a track out of its list and returns its row and address.
pub fn remove_track(app: &App, track_id: i32) -> Option<(usize, String)> {
    let model = tracks_of(owner_of(track_id)?)?;
    let (row, track) = row_of(&model, track_id)?;
    model.remove(row);
    renumber(&model);
    LIBRARY.with_borrow_mut(|library| library.owners.remove(&track_id));
    refresh(app);
    touch();
    Some((row, track.uri.into()))
}

/// Keeps a collection that was only opened so far.
pub fn keep(app: &App, id: i32) {
    let [kept, visitors] = lists();
    let Some(index) = visitors.iter().position(|c| c.id == id) else {
        return;
    };
    kept.insert(0, visitors.remove(index));
    LIBRARY.with_borrow_mut(|library| library.added.insert(id, now()));
    refresh(app);
    touch();
}

pub fn on_playlist(done: impl Fn(i32) + 'static) {
    LIBRARY.with_borrow_mut(|library| library.on_playlist = Some(Rc::new(done)));
}

pub fn on_finished(done: impl Fn() + 'static) {
    LIBRARY.with_borrow_mut(|library| library.on_finished = Some(Rc::new(done)));
}

/// The folder that holds all files of a collection, below the download folder.
/// `None` without any files.
pub fn folder(id: i32) -> Option<String> {
    let files = tracks_of(id)?
        .iter()
        .filter(|track| track.state == TrackState::Done && !track.file.is_empty())
        .map(|track| track.file.to_string())
        .collect::<Vec<_>>();
    common_folder(&files)
}

fn common_folder(files: &[String]) -> Option<String> {
    let folders = |file: &str| {
        let mut parts: Vec<String> = file.split('/').map(str::to_string).collect();
        parts.pop();
        parts
    };
    let mut common = folders(files.first()?);
    for file in files {
        let same = common
            .iter()
            .zip(folders(file))
            .take_while(|(a, b)| *a == b)
            .count();
        common.truncate(same);
    }
    Some(common.join("/"))
}

/// The title of a collection and its downloaded tracks in their order.
pub fn playlist(id: i32) -> Option<(String, Vec<Entry>)> {
    let entry = |track: Track| Entry {
        artist: track.artist.into(),
        title: track.title.into(),
        seconds: seconds(&track.duration),
        file: track.file.into(),
    };
    let entries: Vec<Entry> = tracks_of(id)?
        .iter()
        .filter(|track| track.state == TrackState::Done && !track.file.is_empty())
        .map(entry)
        .collect();
    (!entries.is_empty()).then_some((find(id)?.title.into(), entries))
}

/// A day as in "Today", "3 Dec" or "3 Dec 2024"; empty for 0.
pub fn date_text(seconds: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    // The calendar begins in March, so that leap days come last.
    let civil = |day: i64| {
        let day = day + 719_468;
        let era = day.div_euclid(146_097);
        let of_era = day.rem_euclid(146_097);
        let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
        let of_year = of_era - (365 * year + year / 4 - year / 100);
        let month = (5 * of_year + 2) / 153;
        let date = of_year - (153 * month + 2) / 5 + 1;
        let month = (month + 2) % 12;
        (year + era * 400 + i64::from(month < 2), month, date)
    };
    let (day, today) = (seconds / 86_400, now() / 86_400);
    if seconds == 0 {
        return String::new();
    }
    let (year, month, date) = civil(day);
    let month = MONTHS[month as usize];
    match today - day {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ if civil(today).0 == year => format!("{date} {month}"),
        _ => format!("{date} {month} {year}"),
    }
}

/// Reads a duration as shown, e.g. "3:42".
fn seconds(duration: &str) -> u32 {
    let (minutes, seconds) = duration.split_once(':').unwrap_or_default();
    let number = |text: &str| text.parse::<u32>().unwrap_or(0);
    number(minutes) * 60 + number(seconds)
}

/// Connects the models to the window.
pub fn attach(app: &App) {
    app.set_collections(ModelRc::from(collections()));
}

pub fn add(app: &App, id: i32, title: &str) {
    LIBRARY.with_borrow_mut(|library| {
        library.tracks.insert(id, Rc::default());
        library.added.insert(id, now());
    });
    collections().insert(0, new_collection(id, title));
    refresh(app);
}

fn new_collection(id: i32, title: &str) -> Collection {
    Collection {
        id,
        title: title.into(),
        kind: "Link".into(),
        info: "Loading…".into(),
        tint: DEFAULT_TINT,
        loading: true,
        ..Default::default()
    }
}

pub fn remove(app: &App, id: i32) {
    LIBRARY.with_borrow_mut(|library| {
        library.tracks.remove(&id);
        library.owners.retain(|_, owner| *owner != id);
        library.sources.remove(&id);
        library.added.remove(&id);
        library.waiting.remove(&id);
        let Library {
            offers,
            owners,
            jobs,
            cover_urls,
            earlier,
            known,
            covers,
            ..
        } = library;
        offers.retain(|track, _| owners.contains_key(track));
        jobs.retain(|track, _| owners.contains_key(track));
        cover_urls.retain(|track, _| owners.contains_key(track));
        earlier.retain(|track| owners.contains_key(track));
        known.retain(|track, _| owners.contains_key(track));
        covers.retain(|track| owners.contains_key(track));
    });
    for model in lists() {
        if let Some(index) = model.iter().position(|c| c.id == id) {
            model.remove(index);
        }
    }
    refresh(app);
    touch();
}

pub fn open(app: &App, id: i32) {
    if app.get_open().id != id {
        set_selecting(app, app.get_open().id, false);
    }
    FILTER.take();
    set_visible(app, id, 0, 20);
    if let (Some(collection), Some(tracks)) = (find(id), tracks_of(id)) {
        if crate::tempo::order_of(&collection.uri) != crate::tempo::Order::Own {
            app.set_open(collection);
            sorted(app, id);
            app.invoke_show_collection();
            return;
        }
        app.set_open(collection);
        app.set_tracks(ModelRc::from(tracks));
        app.invoke_show_collection();
    }
}

pub fn find(id: i32) -> Option<Collection> {
    lists()
        .iter()
        .find_map(|model| model.iter().find(|c| c.id == id))
}

pub fn update(app: &App, id: i32, change: impl FnOnce(&mut Collection)) {
    apply(app, id, change);
    touch();
}

fn apply(app: &App, id: i32, change: impl FnOnce(&mut Collection)) {
    let found = lists().into_iter().find_map(|model| {
        let (index, collection) = model.iter().enumerate().find(|(_, c)| c.id == id)?;
        Some((model, index, collection))
    });
    if let Some((model, index, mut collection)) = found {
        change(&mut collection);
        if app.get_open().id == id {
            app.set_open(collection.clone());
        }
        model.set_row_data(index, collection);
    }
}

pub fn set_tracks(app: &App, id: i32, tracks: Vec<Track>) {
    if let Some(model) = tracks_of(id) {
        LIBRARY.with_borrow_mut(|library| {
            library.owners.extend(tracks.iter().map(|t| (t.id, id)));
            library
                .by_uri
                .extend(tracks.iter().map(|t| (t.uri.clone(), t.id)));
            let done = tracks.iter().filter(|t| !t.file.is_empty());
            library
                .files
                .extend(done.map(|t| (t.uri.clone(), t.file.clone())));
        });
        model.set_vec(tracks);
        refresh(app);
    }
}

pub fn update_track(app: &App, track_id: i32, change: impl FnOnce(&mut Track)) {
    let Some(model) = owner_of(track_id).and_then(tracks_of) else {
        return;
    };
    let found = row_of(&model, track_id);
    if let Some((index, mut track)) = found {
        let old_state = track.state;
        change(&mut track);
        let state = track.state;
        if state != old_state && state == TrackState::Done && !track.file.is_empty() {
            saved(track.uri.clone(), track.file.clone());
        }
        model.set_row_data(index, track);
        // Loading details changes many rows but no counters.
        if state != old_state || state == TrackState::Active {
            refresh(app);
        }
        // Progress is not worth saving.
        if state != old_state || state != TrackState::Active {
            touch();
        }
    }
}

/// The row of a song.
pub fn by_song(uri: &str) -> Option<i32> {
    LIBRARY.with_borrow(|library| library.by_uri.get(uri).copied())
}

/// The first row on screen, for loading its details first.
pub fn first_visible(id: i32) -> Option<i32> {
    let (open, first, _) = LIBRARY.with_borrow(|library| library.visible);
    let track = tracks_of(id).filter(|_| open == id)?.row_data(first)?;
    Some(track.id)
}

/// Tracks nothing is known about yet.
pub fn without_details(id: i32) -> Vec<(i32, Job)> {
    let ids: Vec<i32> = tracks_of(id)
        .iter()
        .flat_map(|model| model.iter())
        .map(|track| track.id)
        .collect();
    LIBRARY.with_borrow(|library| {
        ids.into_iter()
            .filter(|id| !library.known.contains_key(id))
            .filter_map(|id| Some((id, library.jobs.get(&id)?.clone())))
            .collect()
    })
}

pub fn set_details(app: &App, id: i32, details: Vec<(i32, Details)>) {
    for (track_id, details) in details {
        LIBRARY.with_borrow_mut(|library| {
            library.offers.insert(track_id, details.offer);
            library.known.insert(track_id, details.known.clone());
            if let Some(url) = details.cover_url {
                library.cover_urls.insert(track_id, url);
            }
            if let Some(job) = library.jobs.get(&track_id) {
                let links = Links {
                    album: details.album,
                    artists: details.artists,
                    about: details.about.clone(),
                    date: details.date,
                };
                library.links.insert(job.uri.to_uri().into(), links);
            }
        });
        let size = size_text(estimate(track_id));
        update_track(app, track_id, |track| {
            track.title = details.known.title.into();
            track.artist = details.known.artist.into();
            track.album = details.known.album.into();
            track.duration = crate::worker::duration(details.duration_ms).into();
            track.size = size;
            track.about = details.about.into();
            track.date = date_text(details.date).into();
        });
    }
    show_total(app, id);
    request_covers(app);
    crate::playback::details_changed(app);
}

/// What is needed to look for an earlier download.
pub fn known(track_id: i32) -> Option<(Known, Offer)> {
    LIBRARY.with_borrow(|library| {
        let known = library.known.get(&track_id)?.clone();
        Some((known, library.offers.get(&track_id)?.clone()))
    })
}

/// A row for a track until its details are known.
pub fn placeholder(id: i32, number: i32, job: &Job) -> Track {
    Track {
        id,
        uri: job.uri.to_uri().into(),
        number,
        title: format!("Track {number}").into(),
        local: is_local(&job.uri.to_uri()),
        ..Default::default()
    }
}

/// Tracks to try again, by collection: those of `only`, or all.
pub fn failed(only: Option<i32>) -> Vec<(i32, Vec<i32>)> {
    let failed = |c: Collection| {
        let tracks = tracks_of(c.id)?;
        let rows = tracks.iter().filter(|t| t.state == TrackState::Failed);
        Some((c.id, rows.map(|track| track.id).collect::<Vec<_>>()))
    };
    collections()
        .iter()
        .filter(|c| only.is_none_or(|id| id == c.id))
        .filter_map(failed)
        .filter(|(_, tracks)| !tracks.is_empty())
        .collect()
}

/// Whether a collection or one of its tracks contains the text.
pub fn matches(id: i32, text: &str) -> bool {
    let text = text.trim().to_lowercase();
    let found = |field: &SharedString| field.to_lowercase().contains(&text);
    find(id).is_some_and(|c| found(&c.title) || found(&c.artist))
        || tracks_of(id)
            .iter()
            .flat_map(|model| model.iter())
            .any(|track| found(&track.title) || found(&track.artist))
}

/// Marks tracks for download and returns their ids: the given ones, or all
/// of the collection that still need it.
pub fn enqueue(app: &App, collection_id: i32, only: Option<&[i32]>) -> Vec<i32> {
    let Some(model) = tracks_of(collection_id) else {
        return Vec::new();
    };
    // Whoever downloads something wants to find it again.
    keep(app, collection_id);
    let mut ids = Vec::new();
    for (index, mut track) in model.iter().enumerate() {
        let wanted = only.is_none_or(|ids| ids.contains(&track.id));
        if wanted && startable(track.state) && !track.local {
            ids.push(track.id);
            track.state = TrackState::Waiting;
            track.progress = 0.0;
            track.detail = "Waiting".into();
            model.set_row_data(index, track);
        }
    }
    refresh(app);
    ids
}

pub fn enqueue_track(app: &App, track_id: i32) -> Vec<i32> {
    match owner_of(track_id) {
        Some(owner) => enqueue(app, owner, Some(&[track_id])),
        None => Vec::new(),
    }
}

/// A download has ended, so the player can use its file.
fn saved(uri: SharedString, file: SharedString) {
    crate::playback::send(spotiplayer_player::Command::SetFile(
        uri.to_string(),
        Some(file.to_string()),
    ));
    LIBRARY.with_borrow_mut(|library| library.files.insert(uri, file));
}

mod playing {
    use spotiplayer_player::{Context, Item};

    use super::*;

    pub fn track(id: i32) -> Option<Track> {
        let model = owner_of(id).and_then(tracks_of)?;
        row_of(&model, id).map(|(_, track)| track)
    }

    fn to_item(library: &Library, track: &Track) -> Item {
        Item {
            uri: track.uri.to_string(),
            title: track.title.to_string(),
            artist: track.artist.to_string(),
            album: track.album.to_string(),
            cover_url: library.cover_urls.get(&track.id).cloned(),
            duration_ms: seconds(&track.duration) * 1000,
            file: library
                .files
                .get(&track.uri)
                .map(|file| file.to_string())
                .or_else(|| without_download(&track.uri)),
            suggested: false,
            spoken: false,
        }
    }

    /// What is known about a track in the library.
    pub fn item(uri: &str) -> Option<Item> {
        let id = LIBRARY.with_borrow(|library| library.by_uri.get(uri).copied())?;
        let track = track(id)?;
        Some(LIBRARY.with_borrow(|library| to_item(library, &track)))
    }

    /// All tracks of a collection with their ids, for the player.
    pub fn items(id: i32) -> Option<(Context, Vec<(i32, Item)>)> {
        let collection = find(id)?;
        let tracks = tracks_of(id)?;
        // As it is shown, so the next song is the one below.
        let mut tracks: Vec<Track> = tracks.iter().collect();
        match crate::tempo::order_of(&collection.uri) {
            crate::tempo::Order::Own => {}
            order => {
                tracks.iter_mut().for_each(|t| crate::tempo::fill(order, t));
                let sorting = order.of(tracks.iter().cloned());
                tracks.sort_by(|a, b| sorting.compare(a, b));
            }
        }
        let context = Context {
            uri: collection.uri.into(),
            kind: collection.kind.into(),
            title: collection.title.into(),
        };
        let items = LIBRARY.with_borrow(|library| {
            let items = tracks.iter().map(|t| (t.id, to_item(library, t)));
            items.collect()
        });
        Some((context, items))
    }
}

pub use playing::{item, items, track};

fn startable(state: TrackState) -> bool {
    matches!(
        state,
        TrackState::Idle | TrackState::Failed | TrackState::Cancelled
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_common_folder() {
        let folder = |files: &[&str]| {
            let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
            common_folder(&files)
        };
        assert_eq!(folder(&[]), None);
        assert_eq!(folder(&["a.ogg"]).as_deref(), Some(""));
        assert_eq!(folder(&["A/B/1.ogg", "A/B/2.ogg"]).as_deref(), Some("A/B"));
        assert_eq!(folder(&["A/B/1.ogg", "A/BC/2.ogg"]).as_deref(), Some("A"));
        assert_eq!(folder(&["A/1.ogg", "2.ogg"]).as_deref(), Some(""));
    }

    #[test]
    fn reads_durations() {
        assert_eq!(seconds("3:42"), 222);
        assert_eq!(seconds("61:01"), 3661);
        assert_eq!(seconds(""), 0);
    }

    #[test]
    fn only_unfinished_tracks_can_be_started() {
        use TrackState::*;
        assert!([Idle, Failed, Cancelled].into_iter().all(startable));
        assert!(![Waiting, Active, Done].into_iter().any(startable));
    }
}
