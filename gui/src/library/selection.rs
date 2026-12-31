//! Choosing single songs, to download them or to play them next.

use std::collections::HashSet;

use slint::Model;

use super::{apply, owner_of, tracks_of};
use crate::{App, Track};

/// Changes which tracks are picked.
fn select(app: &App, id: i32, selecting: bool, pick: impl Fn(&Track) -> bool) {
    let Some(model) = tracks_of(id) else {
        return;
    };
    let mut count = 0;
    for (index, mut track) in model.iter().enumerate() {
        let selected = selecting && pick(&track);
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

/// Picks all tracks, or none if all are picked. While the user searches in the
/// list, only what is found counts.
pub fn select_all(app: &App, id: i32) {
    let shown: Vec<Track> = app.get_tracks().iter().collect();
    let all = shown.iter().all(|track| track.selected);
    let shown: HashSet<i32> = shown.iter().map(|track| track.id).collect();
    select(app, id, true, |track| {
        if shown.contains(&track.id) {
            !all
        } else {
            track.selected
        }
    });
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
