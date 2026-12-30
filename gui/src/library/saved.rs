//! Keeps the library between two starts.

use std::path::PathBuf;
use std::time::Duration;

use slint::{Color, Model, SharedString};

use super::sizes::show_sizes;
use super::{
    add, collections, date_text, find, is_kept, set_cover_url, set_jobs, set_source, set_tracks,
    tracks_of, update, without_details, LIBRARY,
};
use spotiplayer_core::local::is_local;

use crate::store::{Links, SavedCollection, SavedTrack};
use crate::{store, App, Collection, Track, TrackState};

const SAVE_DELAY: Duration = Duration::from_secs(3);

/// Saves the library a little later, together with other changes.
pub(super) fn touch() {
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
            local: is_local(&uri),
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

pub(super) fn mark_earlier(track_id: i32) {
    LIBRARY.with_borrow_mut(|library| library.earlier.insert(track_id));
}
