//! Loads the covers of the rows that are shown, and forgets others.

use std::rc::Rc;
use std::time::Duration;

use slint::{Image, Model, ModelRc};

use super::{owner_of, row_of, tracks_of, Library, LIBRARY};
use crate::App;

/// Fast scrolling passes many rows whose covers nobody gets to see.
const COVER_DELAY: Duration = Duration::from_millis(120);

/// Covers of tracks to keep in memory.
const MAX_COVERS: usize = 300;

/// Covers to load beyond the visible rows.
const COVER_MARGIN: usize = 5;

pub(super) type CoverLoader = Rc<dyn Fn(Vec<(i32, String)>)>;

pub fn on_covers(load: impl Fn(Vec<(i32, String)>) + 'static) {
    LIBRARY.with_borrow_mut(|library| library.on_covers = Some(Rc::new(load)));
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

pub(super) fn request_covers(app: &App) {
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
    crate::platform::tidy_soon();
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
    crate::platform::tidy_soon();
}
