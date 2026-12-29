//! New songs in lists that are already there, and songs that are in them twice.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use slint::Model;
use spotiplayer_core::Job;

use super::saved::touch;
use super::sizes::show_total;
use super::{
    by_address, collections, find, is_kept, job, placeholder, remove, remove_track, set_jobs,
    set_tracks, startable, tracks_of, update, LIBRARY,
};
use crate::{App, Track};

pub(super) type NewTracks = Rc<dyn Fn(i32, Vec<i32>)>;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::uris;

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
}
