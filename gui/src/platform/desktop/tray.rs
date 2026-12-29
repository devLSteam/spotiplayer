//! Lets the app go on without its window, with an icon next to the clock to
//! bring it back.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

use slint::{CloseRequestResponse, ComponentHandle, PlatformError};

use super::super::{NowPlaying, Remote};
use super::raise;
use crate::{App, Tray};

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
    static STAYS: Cell<bool> = const { Cell::new(false) };
}

static COMMAND: OnceLock<fn(Remote)> = OnceLock::new();

pub fn on_command(run: fn(Remote)) {
    let _ = COMMAND.set(run);
}

fn command(what: Remote) {
    if let Some(run) = COMMAND.get() {
        run(what);
    }
}

/// Runs until the user quits, or closes the window if it does not stay.
pub fn run(app: &App) -> Result<(), PlatformError> {
    let weak = app.as_weak();
    app.window().on_close_requested(move || {
        if !STAYS.get() {
            let _ = slint::quit_event_loop();
            return CloseRequestResponse::HideWindow;
        }
        let weak = weak.clone();
        // Asks the system, which may take a moment.
        std::thread::spawn(move || {
            let seen = has_place();
            let _ = weak.upgrade_in_event_loop(move |app| put_away(&app, seen));
        });
        CloseRequestResponse::KeepWindowShown
    });
    app.show()?;
    slint::run_event_loop_until_quit()?;
    TRAY.set(None);
    app.hide()
}

/// Without an icon, only the task bar could bring the window back.
fn put_away(app: &App, seen: bool) {
    let shown = TRAY.with_borrow(Option::is_some);
    if !(seen && shown) {
        app.window().set_minimized(true);
    } else if let Err(e) = app.hide() {
        log::warn!("cannot hide the window: {e}");
    }
}

/// Whether the desktop shows such icons. Some do not. Blocking.
#[cfg(target_os = "linux")]
fn has_place() -> bool {
    const NAME: &str = "org.kde.StatusNotifierWatcher";
    let asked: zbus::Result<bool> = zbus::block_on(async {
        let connection = zbus::Connection::session().await?;
        let watcher = zbus::Proxy::new(&connection, NAME, "/StatusNotifierWatcher", NAME).await?;
        watcher.get_property("IsStatusNotifierHostRegistered").await
    });
    asked.unwrap_or(false)
}

#[cfg(not(target_os = "linux"))]
fn has_place() -> bool {
    true
}

/// Whether the app goes on when its window is closed.
pub fn set_stays(on: bool) {
    STAYS.set(on);
    if !on {
        TRAY.set(None);
        return;
    }
    if TRAY.with_borrow(Option::is_some) {
        return;
    }
    match create() {
        Ok(tray) => TRAY.set(Some(tray)),
        Err(e) => log::warn!("no icon next to the clock: {e}"),
    }
}

fn create() -> Result<Tray, PlatformError> {
    let tray = Tray::new()?;
    tray.on_open(raise);
    let weak = tray.as_weak();
    tray.on_toggle(move || {
        let playing = weak.upgrade().is_some_and(|tray| tray.get_playing());
        command(if playing { Remote::Pause } else { Remote::Play });
    });
    tray.on_next(|| command(Remote::Next));
    tray.on_previous(|| command(Remote::Previous));
    tray.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
    tray.show()?;
    Ok(tray)
}

/// Shows what plays when the pointer rests on the icon.
pub fn show(now: Option<&NowPlaying>) {
    TRAY.with_borrow(|tray| {
        let Some(tray) = tray else { return };
        tray.set_active(now.is_some());
        tray.set_playing(now.is_some_and(|now| now.playing));
        let text = match now {
            Some(now) => format!("{} – {}", now.title, now.artist),
            None => "spotiplayer".into(),
        };
        tray.set_what(text.into());
    });
}
