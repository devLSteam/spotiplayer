//! The window as a small player above all others. It stays the same window, so
//! nothing exists twice.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, LogicalSize, Timer};

use crate::{App, Playback};

const SMALL: LogicalSize = LogicalSize {
    width: 360.0,
    height: 112.0,
};

/// What the large window was like.
#[derive(Clone, Copy)]
struct Before {
    size: LogicalSize,
    maximized: bool,
    player: bool,
}

pub fn connect(app: &App) {
    let before: Rc<Cell<Option<Before>>> = Rc::default();
    let weak = app.as_weak();
    app.global::<Playback>().on_toggle_mini(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let (window, playback) = (app.window(), app.global::<Playback>());
        let old = before.take();
        if old.is_none() {
            crate::usage::used("mini");
            before.set(Some(Before {
                size: window.size().to_logical(window.scale_factor()),
                maximized: window.is_maximized(),
                player: playback.get_open(),
            }));
            // Its background would go on moving unseen.
            playback.set_open(false);
            window.set_maximized(false);
        }
        playback.set_mini(old.is_none());
        // The window first has to learn its new limits.
        let weak = weak.clone();
        Timer::single_shot(Duration::from_millis(50), move || {
            let Some(app) = weak.upgrade() else {
                return;
            };
            app.window().set_size(old.map_or(SMALL, |old| old.size));
            if let Some(old) = old {
                app.window().set_maximized(old.maximized);
                app.global::<Playback>().set_open(old.player);
            }
        });
    });
}
