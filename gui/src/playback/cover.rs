//! The covers of the song and of those around it.

use std::path::PathBuf;

use slint::{ComponentHandle, Image};
use spotiplayer_player::Snapshot;

use super::{show, tell_system, with};
use crate::artwork::Artwork;
use crate::{widgets, App, Playback};

/// Loads the covers of the tracks around the current one.
pub(super) fn prepare_covers() {
    // The next ones, and the current one to come back to.
    const AHEAD: usize = 4;
    with(|state| {
        let next = state.next.iter().take(AHEAD).chain(&state.now.item);
        let mut urls: Vec<String> = Vec::new();
        for url in next.filter_map(|item| item.cover_url.clone()) {
            if !urls.contains(&url) && !state.ready.iter().any(|(known, ..)| *known == url) {
                urls.push(url);
            }
        }
        if !urls.is_empty() {
            state.controller.worker.prepare_covers(urls);
        }
    });
}

pub fn cover_ready(url: String, art: Artwork, file: PathBuf) {
    // With what was before, to go back.
    const MOST: usize = 8;
    with(|state| {
        state.ready.retain(|(known, ..)| *known != url);
        state.ready.push_back((url, art, file));
        if state.ready.len() > MOST {
            state.ready.pop_front();
        }
    });
    widgets::publish();
}

/// Shows a cover once it is loaded, if what plays by then has it.
pub fn show_cover(app: &App, url: &str, art: Artwork, file: PathBuf) {
    let current = with(|state| {
        let item = state.now.item.as_ref();
        let same = item.is_some_and(|item| item.cover_url.as_deref() == Some(url));
        if same {
            state.cover = Some(file);
        }
        same
    });
    if current == Some(true) {
        let playback = app.global::<Playback>();
        playback.set_tint(art.tint);
        playback.set_backdrop(Image::from_rgb8(crate::artwork::blurred(&art.pixels)));
        playback.set_cover(Image::from_rgb8(art.pixels));
        tell_system();
    }
}

/// Something else than the player changed how it looks.
pub fn show_again(app: &App) {
    let now = with(|state| Snapshot {
        position_ms: state.position_ms(),
        ..state.now.clone()
    });
    if let Some(now) = now {
        show(app, now);
    }
}
