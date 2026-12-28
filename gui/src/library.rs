//! The collections and tracks on screen. UI thread only.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::{Color, Image, Model, ModelRc, SharedString, VecModel};

use spotidownloader_core::playlist::Entry;
use spotidownloader_core::uri::LIKED_SONGS;
use spotidownloader_core::{Details, FormatPreference, Job, Known, Offer, Quality};

use crate::store::{self, Links, SavedCollection, SavedTrack};
use crate::{App, Collection, Track, TrackState};

const SAVE_DELAY: Duration = Duration::from_secs(3);
/// Fast scrolling passes many rows whose covers nobody gets to see.
const COVER_DELAY: Duration = Duration::from_millis(120);
/// Covers of tracks to keep in memory.
const MAX_COVERS: usize = 300;
/// Covers to load beyond the visible rows.
const COVER_MARGIN: usize = 5;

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
type NewTracks = Rc<dyn Fn(i32, Vec<i32>)>;
type CoverLoader = Rc<dyn Fn(Vec<(i32, String)>)>;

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

/// Saves the library a little later, together with other changes.
fn touch() {
    let first = LIBRARY.with_borrow_mut(|library| {
        library.path.is_some() && !std::mem::replace(&mut library.changed, true)
    });
    if first {
        slint::Timer::single_shot(SAVE_DELAY, save);
    }
}

/// Saves the library if it changed.
pub fn save() {
    let path = LIBRARY.with_borrow_mut(|library| {
        std::mem::take(&mut library.changed)
            .then(|| library.path.clone())
            .flatten()
    });
    if let Some(path) = path {
        if let Err(e) = store::save(&path, &snapshot()) {
            log::warn!("cannot save the library: {e}");
        }
    }
}

/// The collections that were looked up, oldest first.
fn snapshot() -> Vec<SavedCollection> {
    let mut all: Vec<Collection> = collections().iter().collect();
    all.sort_by_key(|c| c.id);
    all.into_iter().filter_map(to_saved).collect()
}

fn to_saved(c: Collection) -> Option<SavedCollection> {
    let rows: Vec<Track> = tracks_of(c.id)?.iter().collect();
    LIBRARY.with_borrow(|library| {
        let (uri, cover_url) = library.sources.get(&c.id)?.clone();
        let track = |t: Track| {
            let done = t.state == TrackState::Done;
            Some(SavedTrack {
                job: library.jobs.get(&t.id)?.clone(),
                title: t.title.into(),
                artist: t.artist.into(),
                album: t.album.into(),
                duration: t.duration.into(),
                cover_url: library.cover_urls.get(&t.id).cloned(),
                offer: library.offers.get(&t.id).cloned(),
                known: library.known.get(&t.id).cloned(),
                done,
                detail: if done { t.detail.into() } else { String::new() },
                links: library.links.get(&t.uri).cloned(),
                file: t.file.into(),
            })
        };
        Some(SavedCollection {
            uri,
            kind: c.kind.into(),
            title: c.title.into(),
            artist: c.artist.into(),
            info: c.info.into(),
            cover_url,
            tint: [c.tint.red(), c.tint.green(), c.tint.blue()],
            tracks: rows.into_iter().filter_map(track).collect(),
            added_at: library.added.get(&c.id).copied().unwrap_or(0),
            about: c.about.into(),
            follow: c.follow,
            editable: c.editable,
        })
    })
}

/// A cover to load after a restart.
pub enum CoverOf {
    Collection(i32),
    Track(i32),
}

/// A list that is only looked at, to show it at once the next time.
pub fn to_keep(id: i32) -> Option<SavedCollection> {
    let list = find(id).filter(|list| !list.loading && !list.failed && !is_kept(id))?;
    if !without_details(id).is_empty() {
        return None;
    }
    let mut saved = to_saved(list)?;
    for track in &mut saved.tracks {
        // The library knows better what is there.
        track.done = false;
        track.detail.clear();
        track.file.clear();
    }
    Some(saved)
}

/// Fills a list with what was known the last time. `track_id` is the first of
/// as many unused ids as there are tracks.
pub fn show_kept(app: &App, id: i32, saved: SavedCollection, mut track_id: i32) {
    let (uri, cover_url) = (saved.uri.clone(), saved.cover_url.clone());
    put(app, id, saved, &mut track_id);
    // Takes over what is there already, and tells who waits for the tracks.
    set_source(app, id, &uri, cover_url);
}

/// Loads the library of the last time and keeps it at `path` from now on.
/// Returns the first unused ids of collections and tracks, and all covers.
pub fn restore(app: &App, path: PathBuf) -> (i32, i32, Vec<(CoverOf, String)>) {
    let (mut id, mut track_id) = (1, 1);
    let mut covers = Vec::new();
    for saved in store::load(&path) {
        add(app, id, &saved.title);
        let cover = saved.cover_url.clone();
        covers.extend(cover.map(|c| (CoverOf::Collection(id), c)));
        let first = track_id;
        let of_tracks = saved.tracks.iter().map(|track| track.cover_url.clone());
        let of_tracks = (first..).zip(of_tracks);
        covers.extend(of_tracks.filter_map(|(id, c)| Some((CoverOf::Track(id), c?))));
        put(app, id, saved, &mut track_id);
        id += 1;
    }
    LIBRARY.with_borrow_mut(|library| library.path = Some(path));
    (id, track_id, covers)
}

fn put(app: &App, id: i32, saved: SavedCollection, track_id: &mut i32) {
    let mut rows = Vec::new();
    let mut jobs = Vec::new();
    let mut offers = Vec::new();
    let mut known = Vec::new();
    for (number, track) in (1..).zip(saved.tracks) {
        if let Some(url) = track.cover_url {
            set_cover_url(*track_id, url);
        }
        offers.extend(track.offer.map(|offer| (*track_id, offer)));
        known.extend(track.known.map(|known| (*track_id, known)));
        let uri = SharedString::from(track.job.uri.to_uri());
        jobs.push((*track_id, track.job));
        let links = track.links.unwrap_or_default();
        if track.done {
            mark_earlier(*track_id);
        }
        rows.push(Track {
            id: *track_id,
            uri: uri.clone(),
            about: links.about.as_str().into(),
            date: date_text(links.date).into(),
            number,
            title: track.title.into(),
            artist: track.artist.into(),
            album: track.album.into(),
            duration: track.duration.into(),
            state: if track.done {
                TrackState::Done
            } else {
                TrackState::Idle
            },
            progress: if track.done { 1.0 } else { 0.0 },
            detail: track.detail.into(),
            file: track.file.into(),
            ..Default::default()
        });
        if links != Links::default() {
            LIBRARY.with_borrow_mut(|library| library.links.insert(uri, links));
        }
        *track_id += 1;
    }
    let [r, g, b] = saved.tint;
    update(app, id, |c| {
        c.uri = saved.uri.as_str().into();
        c.title = saved.title.into();
        c.editable = saved.editable;
        c.kind = saved.kind.into();
        c.artist = saved.artist.into();
        c.info = saved.info.into();
        c.about = saved.about.into();
        c.follow = saved.follow;
        c.tint = Color::from_rgb_u8(r, g, b);
        c.loading = false;
    });
    set_tracks(app, id, rows);
    set_jobs(jobs);
    LIBRARY.with_borrow_mut(|library| {
        for (track, offer) in offers {
            library.offers.insert(track, offer);
        }
        library.known.extend(known);
        library.sources.insert(id, (saved.uri, saved.cover_url));
        library.added.insert(id, saved.added_at);
    });
    show_sizes(app, id);
}

fn mark_earlier(track_id: i32) {
    LIBRARY.with_borrow_mut(|library| library.earlier.insert(track_id));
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
        app.set_tracks(view(id));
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
    file.or_else(|| crate::demo::file(uri))
}

/// Only shows the tracks of the opened list that contain the text.
pub fn filter(app: &App, text: &str) {
    let id = app.get_open().id;
    let text = text.trim().to_lowercase();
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

/// The rows with songs that are further up already.
fn double_rows(id: i32) -> Vec<i32> {
    let mut seen = std::collections::HashSet::new();
    let tracks = tracks_of(id);
    let tracks = tracks.iter().flat_map(|model| model.iter());
    tracks
        .filter(|track| !seen.insert(track.uri.clone()))
        .map(|track| track.id)
        .collect()
}

pub fn doubles(id: i32) -> usize {
    double_rows(id).len()
}

pub fn drop_doubles(app: &App, id: i32) {
    for track in double_rows(id) {
        remove_track(app, track);
    }
}

/// A list was changed at Spotify: looks again at those that are kept or
/// open, and forgets others.
pub fn outdated(app: &App, uri: &str, look: impl Fn(i32)) {
    let Some(id) = by_address(uri) else { return };
    if is_kept(id) || app.get_open().id == id {
        look(id);
    } else {
        remove(app, id);
    }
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

pub fn on_new(download: impl Fn(i32, Vec<i32>) + 'static) {
    LIBRARY.with_borrow_mut(|library| library.on_new = Some(Rc::new(download)));
}

/// Passes on the new tracks of a collection.
pub fn found_new(id: i32, tracks: Vec<i32>) {
    let on_new = LIBRARY.with_borrow(|library| library.on_new.clone());
    if let Some(on_new) = on_new {
        on_new(id, tracks);
    }
}

pub fn on_covers(load: impl Fn(Vec<(i32, String)>) + 'static) {
    LIBRARY.with_borrow_mut(|library| library.on_covers = Some(Rc::new(load)));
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

/// Roughly how many bytes are needed to download the rest of a collection,
/// or only of some tracks, after what is already waiting.
pub fn needed(collection_id: i32, only: Option<&[i32]>) -> u64 {
    // Until Spotify has answered, a song is taken to be 3:30 long.
    let (format, quality) = LIBRARY.with_borrow(|library| library.choice);
    let usual = Offer::sample(210_000)
        .estimate(format, quality)
        .unwrap_or(0);
    let mut sum = 0;
    for collection in collections().iter() {
        for track in tracks_of(collection.id).iter().flat_map(|m| m.iter()) {
            let open = matches!(track.state, TrackState::Waiting | TrackState::Active);
            let wanted = collection.id == collection_id
                && startable(track.state)
                && only.is_none_or(|ids| ids.contains(&track.id));
            if open || wanted {
                sum += estimate(track.id).unwrap_or(usual);
            }
        }
    }
    sum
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

/// Notes which rows are on screen and loads their covers a little later.
pub fn set_visible(app: &App, id: i32, first: usize, last: usize) {
    LIBRARY.with_borrow_mut(|library| library.visible = (id, first, last));
    let app = slint::ComponentHandle::as_weak(app);
    slint::Timer::single_shot(COVER_DELAY, move || {
        if let Some(app) = app.upgrade() {
            // Once the scrolling pauses.
            let now = LIBRARY.with_borrow(|library| library.visible);
            if now == (id, first, last) {
                request_covers(&app);
            }
        }
    });
}

/// Asks again for what the rows on screen need.
pub fn look_again(app: &App) {
    let (id, first, last) = LIBRARY.with_borrow(|library| library.visible);
    set_visible(app, id, first, last);
}

/// The row of a song.
pub fn by_song(uri: &str) -> Option<i32> {
    LIBRARY.with_borrow(|library| library.by_uri.get(uri).copied())
}

fn request_covers(app: &App) {
    let (id, first, last) = LIBRARY.with_borrow(|library| library.visible);
    // The list on screen may show only some of the tracks.
    let model = if app.get_open().id == id {
        app.get_tracks()
    } else {
        tracks_of(id).map(ModelRc::from).unwrap_or_default()
    };
    let rows = first.saturating_sub(COVER_MARGIN)..(last + COVER_MARGIN).min(model.row_count());
    crate::mix::shown(
        app,
        rows.clone()
            .filter_map(|row| Some(model.row_data(row)?.uri.into())),
    );
    let shown: Vec<i32> = rows
        .filter_map(|row| model.row_data(row))
        .filter(|track| track.cover.size().width == 0)
        .map(|track| track.id)
        .collect();
    let wanted: Vec<(i32, String)> = LIBRARY.with_borrow_mut(|library| {
        let Library {
            covers, cover_urls, ..
        } = library;
        let new = shown.into_iter().filter(|id| !covers.contains(id));
        let new: Vec<_> = new
            .filter_map(|id| Some((id, cover_urls.get(&id)?.clone())))
            .collect();
        covers.extend(new.iter().map(|(id, _)| *id));
        new
    });
    forget_covers(app);
    let load = LIBRARY.with_borrow(|library| library.on_covers.clone());
    if let Some(load) = load.filter(|_| !wanted.is_empty()) {
        load(wanted);
    }
}

/// Every cover costs memory, so the ones out of sight go when there are many.
fn forget_covers(app: &App) {
    let old: Vec<i32> = LIBRARY.with_borrow_mut(|library| {
        let excess = library.covers.len().saturating_sub(MAX_COVERS);
        library.covers.drain(..excess).collect()
    });
    for id in old {
        set_image(app, id, Image::default());
    }
}

fn set_image(app: &App, track_id: i32, cover: Image) {
    let Some(model) = owner_of(track_id).and_then(tracks_of) else {
        return;
    };
    let found = row_of(&model, track_id);
    if let Some((index, mut track)) = found {
        track.cover = cover.clone();
        model.set_row_data(index, track);
    }
    let _ = app;
}

/// Shows a cover that was loaded, or with `None` allows to try again.
pub fn show_cover(app: &App, track_id: i32, cover: Option<Image>) {
    LIBRARY.with_borrow_mut(|library| {
        library.covers.retain(|id| *id != track_id);
        if cover.is_some() {
            library.covers.push_back(track_id);
        }
    });
    if let Some(cover) = cover {
        set_image(app, track_id, cover);
    }
    forget_covers(app);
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

/// Lists that can grow: id and address, oldest first.
pub fn growing() -> Vec<(i32, String)> {
    let mut found: Vec<(i32, String)> = collections()
        .iter()
        .filter(|c| matches!(c.kind.as_str(), "Playlist" | "Artist" | "Podcast"))
        .filter(|c| !c.busy && !c.loading)
        .filter_map(|c| {
            let source = LIBRARY.with_borrow(|library| library.sources.get(&c.id).cloned());
            Some((c.id, source?.0))
        })
        .collect();
    found.sort();
    found
}

/// Those of [`growing`] whose new songs are downloaded without asking.
pub fn followed() -> Vec<(i32, String)> {
    let follows = |id: i32| find(id).is_some_and(|c| c.follow);
    let mut lists = growing();
    lists.retain(|(id, _)| follows(*id));
    lists
}

pub fn set_follow(app: &App, id: i32, follow: bool) {
    update(app, id, |c| c.follow = follow);
    touch();
}

#[derive(Debug, PartialEq)]
enum Slot {
    Old(usize),
    New(usize),
}

/// Brings a list up to date: takes the address of each old row and whether to
/// keep it in any case, and the new addresses in their order.
fn merged(old: &[(String, bool)], new: &[String]) -> Vec<Slot> {
    // The same song can be in a playlist several times.
    let mut rows: HashMap<&str, VecDeque<usize>> = HashMap::new();
    for (index, (uri, _)) in old.iter().enumerate() {
        rows.entry(uri).or_default().push_back(index);
    }
    let mut slots: Vec<Slot> = new
        .iter()
        .enumerate()
        .map(|(index, uri)| {
            let known = rows.get_mut(uri.as_str()).and_then(VecDeque::pop_front);
            known.map_or(Slot::New(index), Slot::Old)
        })
        .collect();
    let mut gone: Vec<usize> = rows.into_values().flatten().collect();
    gone.sort();
    slots.extend(gone.into_iter().filter(|i| old[*i].1).map(Slot::Old));
    slots
}

/// Adds what is new in a list and returns the ids of these tracks. Tracks that
/// are no longer in it stay if they were downloaded and the list is kept.
pub fn merge(app: &App, id: i32, info: &str, jobs: Vec<(i32, Job)>) -> Vec<i32> {
    let Some(model) = tracks_of(id) else {
        return Vec::new();
    };
    let rows: Vec<Track> = model.iter().collect();
    let kept = is_kept(id);
    let old: Vec<(String, bool)> = rows
        .iter()
        .map(|track| {
            let uri = job(track.id).map(|job| job.uri.to_uri());
            let keep = kept && !startable(track.state);
            (uri.unwrap_or_default(), keep)
        })
        .collect();
    let new: Vec<String> = jobs.iter().map(|(_, job)| job.uri.to_uri()).collect();
    let mut added = Vec::new();
    let merged: Vec<Track> = (1..)
        .zip(merged(&old, &new))
        .map(|(number, slot)| match slot {
            Slot::Old(index) => Track {
                number,
                ..rows[index].clone()
            },
            Slot::New(index) => {
                added.push(jobs[index].clone());
                placeholder(jobs[index].0, number, &jobs[index].1)
            }
        })
        .collect();
    let ids = added.iter().map(|(id, _)| *id).collect();
    set_jobs(added);
    set_tracks(app, id, merged);
    update(app, id, |c| c.info = info.into());
    show_total(app, id);
    ids
}

/// A row for a track until its details are known.
pub fn placeholder(id: i32, number: i32, job: &Job) -> Track {
    Track {
        id,
        uri: job.uri.to_uri().into(),
        number,
        title: format!("Track {number}").into(),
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

/// Changes which tracks are picked. Only those that can be started can be.
fn select(app: &App, id: i32, selecting: bool, pick: impl Fn(&Track) -> bool) {
    let Some(model) = tracks_of(id) else {
        return;
    };
    let mut count = 0;
    for (index, mut track) in model.iter().enumerate() {
        let selected = selecting && startable(track.state) && pick(&track);
        count += i32::from(selected);
        if track.selected != selected {
            track.selected = selected;
            model.set_row_data(index, track);
        }
    }
    apply(app, id, |c| {
        c.selecting = selecting;
        c.selected_count = count;
    });
}

pub fn set_selecting(app: &App, id: i32, selecting: bool) {
    select(app, id, selecting, |_| false);
}

/// Picks all tracks, or none if all are picked.
pub fn select_all(app: &App, id: i32) {
    let all = tracks_of(id)
        .iter()
        .flat_map(|model| model.iter())
        .all(|track| track.selected || !startable(track.state));
    select(app, id, true, |_| !all);
}

pub fn toggle_selected(app: &App, track_id: i32) {
    if let Some(owner) = owner_of(track_id) {
        select(app, owner, true, |track| {
            track.selected != (track.id == track_id)
        });
    }
}

pub fn selected(id: i32) -> Vec<i32> {
    tracks_of(id)
        .iter()
        .flat_map(|model| model.iter())
        .filter(|track| track.selected)
        .map(|track| track.id)
        .collect()
}

fn estimate(track_id: i32) -> Option<u64> {
    LIBRARY.with_borrow(|library| {
        let (format, quality) = library.choice;
        library.offers.get(&track_id)?.estimate(format, quality)
    })
}

/// Remembers what is offered for a track and shows how large it will be.
#[doc(hidden)]
pub fn set_offer(app: &App, track_id: i32, offer: Offer) {
    let Some(owner) = owner_of(track_id) else {
        return;
    };
    LIBRARY.with_borrow_mut(|library| library.offers.insert(track_id, offer));
    let size = estimate(track_id);
    update_track(app, track_id, |track| track.size = size_text(size));
    show_total(app, owner);
}

/// Applies the chosen format and quality to all sizes on screen.
pub fn set_choice(app: &App, format: FormatPreference, quality: Quality) {
    let choice = (format, quality);
    if LIBRARY.with_borrow_mut(|library| std::mem::replace(&mut library.choice, choice)) == choice {
        return;
    }
    for collection in collections().iter() {
        show_sizes(app, collection.id);
    }
}

fn show_sizes(app: &App, collection_id: i32) {
    let Some(model) = tracks_of(collection_id) else {
        return;
    };
    for (index, mut track) in model.iter().enumerate() {
        let size = size_text(estimate(track.id));
        if track.size != size {
            track.size = size;
            model.set_row_data(index, track);
        }
    }
    show_total(app, collection_id);
}

fn show_total(app: &App, collection_id: i32) {
    let Some(model) = tracks_of(collection_id) else {
        return;
    };
    let known: Vec<u64> = model.iter().filter_map(|t| estimate(t.id)).collect();
    let size = size_text(total(&known, model.row_count()));
    apply(app, collection_id, |c| c.size = size);
}

/// Long playlists only have details for the first tracks; the others are
/// assumed to be as large as those on average.
fn total(known: &[u64], tracks: usize) -> Option<u64> {
    let average = known.iter().sum::<u64>().checked_div(known.len() as u64)?;
    Some(average * tracks as u64)
}

pub fn size_text(bytes: Option<u64>) -> SharedString {
    match bytes.map(|b| b as f64 / (1024.0 * 1024.0)) {
        None => Default::default(),
        Some(mb) if mb >= 1000.0 => format!("≈ {:.1} GB", mb / 1024.0).into(),
        Some(mb) if mb >= 100.0 => format!("≈ {mb:.0} MB").into(),
        Some(mb) => format!("≈ {mb:.1} MB").into(),
    }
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
        if wanted && startable(track.state) {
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

/// Fills the page with the downloads: the running one, then what failed and
/// what waits.
fn show_downloads(app: &App, mut open: Vec<Track>, current: Option<(Track, Color)>) {
    use slint::ComponentHandle;
    const MAX_SHOWN: usize = 100;
    thread_local! {
        static SHOWN: Rc<VecModel<Track>> = Rc::default();
    }
    open.sort_by_key(|track| track.state != TrackState::Failed);
    open.splice(0..0, current.map(|(track, _)| track));
    let downloads = app.global::<crate::DownloadList>();
    downloads.set_hidden(open.len().saturating_sub(MAX_SHOWN) as i32);
    open.truncate(MAX_SHOWN);
    let model = SHOWN.with(Rc::clone);
    if model.row_count() == open.len() {
        for (index, track) in open.into_iter().enumerate() {
            if model.row_data(index).as_ref() != Some(&track) {
                model.set_row_data(index, track);
            }
        }
    } else {
        model.set_vec(open);
    }
    if downloads.get_tracks().row_count() == 0 && model.row_count() > 0 {
        downloads.set_tracks(ModelRc::from(model));
    }
}

/// A download has ended, so the player can use its file.
fn saved(uri: SharedString, file: SharedString) {
    crate::playback::send(spotidownloader_player::Command::SetFile(
        uri.to_string(),
        Some(file.to_string()),
    ));
    LIBRARY.with_borrow_mut(|library| library.files.insert(uri, file));
}

mod playing {
    use spotidownloader_player::{Context, Item};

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
                .or_else(|| crate::demo::file(&track.uri)),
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

#[derive(Default, Clone, Copy)]
struct Counts {
    total: usize,
    done: usize,
    failed: usize,
    /// Waiting or running.
    open: usize,
}

impl Counts {
    fn add(&mut self, state: TrackState) {
        self.total += 1;
        match state {
            TrackState::Done => self.done += 1,
            TrackState::Failed => self.failed += 1,
            TrackState::Waiting | TrackState::Active => self.open += 1,
            TrackState::Idle | TrackState::Cancelled => {}
        }
    }

    fn status(&self) -> String {
        if self.done + self.failed + self.open == 0 {
            return String::new();
        }
        if self.done == self.total {
            return "Downloaded".to_string();
        }
        let mut text = format!("{} of {} downloaded", self.done, self.total);
        if self.failed > 0 {
            text += &format!(", {} failed", self.failed);
        }
        text
    }
}

/// Sorts by what is left to do: running, unfinished and finished collections,
/// each with the newest first and a heading if there are several groups.
fn grouped(mut collections: Vec<Collection>) -> Vec<Collection> {
    const HEADINGS: [&str; 3] = ["Downloading", "Not finished", "Downloaded"];
    let group = |c: &Collection| match (c.busy, c.done) {
        (true, _) => 0,
        (false, false) => 1,
        (false, true) => 2,
    };
    collections.sort_by_key(|c| (group(c), std::cmp::Reverse(c.id)));
    let mut last = None;
    let several = collections.first().map(group) != collections.last().map(group);
    // A single group needs no title, unless everything is finished.
    let titled = several || collections.first().is_some_and(|c| group(c) == 2);
    for collection in &mut collections {
        let current = Some(group(collection));
        collection.heading = match current {
            Some(index) if titled && current != last => HEADINGS[index].into(),
            _ => Default::default(),
        };
        last = current;
    }
    collections
}

/// Recomputes everything derived from the track states.
pub fn refresh(app: &App) {
    let mut all = Counts::default();
    let mut partial = 0.0;
    let mut current = None;
    let mut ended = Vec::new();
    let mut open: Vec<Track> = Vec::new();
    for collection in collections().iter() {
        let mut counts = Counts::default();
        let mut active = 0.0;
        let mut earlier = 0;
        for track in tracks_of(collection.id)
            .iter()
            .flat_map(|model| model.iter())
        {
            counts.add(track.state);
            if LIBRARY.with_borrow(|library| library.earlier.contains(&track.id)) {
                earlier += 1;
            }
            if track.state == TrackState::Active {
                partial += track.progress;
                active += track.progress;
                current = Some((track, collection.tint));
            } else if matches!(track.state, TrackState::Waiting | TrackState::Failed) {
                open.push(track);
            }
        }
        let status = counts.status();
        let progress = match counts.total {
            0 => 0.0,
            total => (counts.done as f32 + active) / total as f32,
        };
        let busy = counts.open > 0;
        let done = counts.total > 0 && counts.done == counts.total;
        if collection.status != status
            || collection.busy != busy
            || collection.done != done
            || collection.progress != progress
            || collection.failed_count != counts.failed as i32
        {
            if collection.busy && !busy && collection.kind == "Playlist" {
                ended.push(collection.id);
            }
            apply(app, collection.id, |c| {
                c.status = status.into();
                c.busy = busy;
                c.done = done;
                c.saved = counts.done > 0;
                c.failed_count = counts.failed as i32;
                c.progress = progress;
            });
        }
        // Collections without any download do not count as remaining work.
        if counts.done + counts.failed + counts.open > 0 {
            all.done += counts.done.saturating_sub(earlier);
            all.failed += counts.failed;
            all.open += counts.open;
        }
    }

    let model = collections();
    let old: Vec<Collection> = model.iter().collect();
    let new = grouped(old.clone());
    let same = |(a, b): (&Collection, &Collection)| a.id == b.id && a.heading == b.heading;
    if !old.iter().zip(&new).all(same) {
        model.set_vec(new);
    }

    crate::pages::library_changed(app);
    all.total = all.done + all.failed + all.open;
    app.set_summary(all.status().into());
    app.set_failed_total(all.failed as i32);
    app.set_has_liked(
        LIBRARY.with_borrow(|library| library.sources.values().any(|(uri, _)| uri == LIKED_SONGS)),
    );
    let finished = app.get_busy() && all.open == 0;
    app.set_busy(all.open > 0);
    app.set_total_progress(if all.total == 0 {
        0.0
    } else {
        ((all.done + all.failed) as f32 + partial) / all.total as f32
    });
    show_downloads(app, open, current);
    crate::update_work(app);
    let on_playlist = LIBRARY.with_borrow(|library| library.on_playlist.clone());
    if let Some(on_playlist) = on_playlist {
        ended.into_iter().for_each(|id| on_playlist(id));
    }
    if finished {
        let on_finished = LIBRARY.with_borrow(|library| library.on_finished.clone());
        if let Some(on_finished) = on_finished {
            on_finished();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(states: &[TrackState]) -> String {
        let mut counts = Counts::default();
        states.iter().for_each(|state| counts.add(*state));
        counts.status()
    }

    #[test]
    fn describes_the_state() {
        use TrackState::*;
        assert_eq!(status(&[]), "");
        assert_eq!(status(&[Idle, Idle]), "");
        assert_eq!(status(&[Done, Done]), "Downloaded");
        assert_eq!(status(&[Done, Active, Waiting]), "1 of 3 downloaded");
        assert_eq!(status(&[Done, Failed]), "1 of 2 downloaded, 1 failed");
    }

    #[test]
    fn estimates_sizes() {
        const MB: u64 = 1024 * 1024;
        assert_eq!(total(&[], 5), None);
        assert_eq!(total(&[8 * MB, 10 * MB], 4), Some(36 * MB));
        assert_eq!(size_text(None), "");
        assert_eq!(size_text(Some(8 * MB + MB / 2)), "≈ 8.5 MB");
        assert_eq!(size_text(Some(250 * MB)), "≈ 250 MB");
        assert_eq!(size_text(Some(1536 * MB)), "≈ 1.5 GB");
    }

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
    fn merges_new_tracks() {
        use Slot::*;
        let old = |rows: &[(&str, bool)]| -> Vec<(String, bool)> {
            rows.iter().map(|(u, k)| (u.to_string(), *k)).collect()
        };
        let list = |uris: &[&str]| -> Vec<String> { uris.iter().map(|u| u.to_string()).collect() };
        // "b" was removed but is downloaded, "c" is just gone.
        let rows = old(&[("a", false), ("b", true), ("c", false), ("d", true)]);
        assert_eq!(
            merged(&rows, &list(&["x", "d", "a", "a"])),
            [New(0), Old(3), Old(0), New(3), Old(1)]
        );
        let twice = old(&[("a", true), ("a", false)]);
        assert_eq!(merged(&twice, &list(&["a", "a"])), [Old(0), Old(1)]);
    }

    #[test]
    fn reads_durations() {
        assert_eq!(seconds("3:42"), 222);
        assert_eq!(seconds("61:01"), 3661);
        assert_eq!(seconds(""), 0);
    }

    #[test]
    fn groups_collections_by_what_is_left() {
        let collection = |id, busy, done| Collection {
            id,
            busy,
            done,
            ..Default::default()
        };
        let list = |sample: Vec<Collection>| -> Vec<(i32, String)> {
            let rows = grouped(sample).into_iter();
            rows.map(|c| (c.id, c.heading.to_string())).collect()
        };
        let row = |id, heading: &str| (id, heading.to_string());
        assert_eq!(
            list(vec![
                collection(5, false, true),
                collection(4, false, false),
                collection(3, true, false),
                collection(2, false, true),
                collection(1, false, false),
            ]),
            [
                row(3, "Downloading"),
                row(4, "Not finished"),
                row(1, ""),
                row(5, "Downloaded"),
                row(2, ""),
            ]
        );
        assert_eq!(list(vec![collection(1, false, false)]), [row(1, "")]);
        assert_eq!(
            list(vec![collection(1, false, true)]),
            [row(1, "Downloaded")]
        );
        assert!(list(vec![]).is_empty());
    }

    #[test]
    fn only_unfinished_tracks_can_be_started() {
        use TrackState::*;
        assert!([Idle, Failed, Cancelled].into_iter().all(startable));
        assert!(![Waiting, Active, Done].into_iter().any(startable));
    }
}
