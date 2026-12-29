//! Choosing single songs to download.

use slint::Model;

use super::{apply, owner_of, startable, tracks_of};
use crate::{App, Track};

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
