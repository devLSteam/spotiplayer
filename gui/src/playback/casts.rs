//! Chromecast devices and network players, which play the queue of this
//! device. They are looked for as long as the menu for devices is open.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use slint::{ComponentHandle, Timer, TimerMode};
use spotiplayer_player::cast::{self, Target};

use super::{with, State};
use crate::{demo, menu, platform, together, usage, App, Playback, Sheet};

/// How often to look whether the menu is still open.
const GLANCE: Duration = Duration::from_millis(500);

/// The device in the menu that stands for this one, if Spotify has none.
const HERE: &str = "here";

/// The device that plays for this one.
pub(super) struct Cast {
    target: Target,
    volume: Option<f32>,
}

/// The number of the current search, or a higher one if there is none.
static SEARCH: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static WATCH: Timer = Timer::default();
}

/// Name, whether it has a screen, whether it plays now, and the id.
pub struct Row {
    pub id: String,
    pub name: String,
    pub screen: bool,
    pub active: bool,
}

/// What the menu shows. `alone` if there are no devices from Spotify.
pub(super) fn rows(alone: bool) -> Vec<Row> {
    let read = |state: &mut State| {
        let active = state.cast.as_ref().filter(|_| state.elsewhere.is_none());
        let active = active.map(|cast| cast.target.id.clone());
        let known = state.cast.iter().map(|cast| &cast.target);
        let others = state.casts.iter().filter(|target| {
            let cast = state.cast.as_ref();
            cast.is_none_or(|cast| cast.target.id != target.id)
        });
        let rows = known.chain(others).map(|target| Row {
            id: target.id.clone(),
            name: target.name.clone(),
            screen: target.screen,
            active: active.as_ref() == Some(&target.id),
        });
        let mut rows: Vec<Row> = rows.collect();
        rows.sort_by_key(|row| row.name.to_lowercase());
        if alone && !rows.is_empty() {
            let here = Row {
                id: HERE.into(),
                name: platform::THIS_DEVICE.into(),
                screen: false,
                active: active.is_none(),
            };
            rows.insert(0, here);
        }
        rows
    };
    with(read).unwrap_or_default()
}

/// Whether another device plays the queue of this one.
pub fn is_casting() -> bool {
    with(|state| state.cast.is_some() && state.elsewhere.is_none()) == Some(true)
}

pub(super) fn name(state: &State) -> Option<String> {
    Some(state.cast.as_ref()?.target.name.clone())
}

/// Looks for devices until the menu closes.
pub(super) fn look(app: &App) {
    if demo::active() {
        return;
    }
    let number = SEARCH.fetch_add(1, Ordering::Relaxed) + 1;
    with(|state| state.casts.clear());
    platform::set_multicast(true);
    let weak = app.as_weak();
    let stop = move || {
        let open = weak.upgrade().is_some_and(|app| {
            let open = app.global::<Sheet>().get_open();
            open && menu::shows_devices()
        });
        if !open {
            SEARCH.fetch_add(1, Ordering::Relaxed);
            WATCH.with(Timer::stop);
            if !together::is_hosting() {
                platform::set_multicast(false);
            }
        }
    };
    WATCH.with(|watch| watch.start(TimerMode::Repeated, GLANCE, stop));
    let weak = app.as_weak();
    std::thread::spawn(move || {
        let wanted = move || SEARCH.load(Ordering::Relaxed) == number;
        let found = move |target: Target| {
            let _ = weak.upgrade_in_event_loop(move |app| {
                if wanted() {
                    found(&app, target);
                }
            });
        };
        if let Err(e) = cast::find(&wanted, &found) {
            log::warn!("cannot look for devices to cast to: {}", e.kind());
        }
    });
}

fn found(app: &App, target: Target) {
    let new = with(|state| {
        let known = state.casts.iter_mut().find(|known| known.id == target.id);
        match known {
            Some(known) if *known == target => false,
            Some(known) => {
                *known = target;
                true
            }
            None => {
                state.casts.push(target);
                true
            }
        }
    });
    if new == Some(true) && app.global::<Sheet>().get_open() && menu::shows_devices() {
        show_menu(app);
    }
}

pub(super) fn show_menu(app: &App) {
    let devices = with(|state| state.devices.clone()).unwrap_or_default();
    let rows = rows(devices.is_empty());
    menu::device_menu(app, devices, rows);
}

/// Returns whether it was one of these devices.
pub(super) fn pick(app: &App, id: &str) -> bool {
    if id == HERE {
        stop();
        return true;
    }
    let target = with(|state| {
        let connected = state.cast.iter().map(|cast| &cast.target);
        let mut all = connected.chain(&state.casts);
        all.find(|target| target.id == id).cloned()
    });
    let Some(target) = target.flatten() else {
        return false;
    };
    if with(|state| state.elsewhere.is_some()) == Some(true) && super::along().is_none() {
        super::send_on(spotiplayer_player::Command::Pause);
    }
    together::leave(app);
    app.set_notice(format!("Connecting to {}", target.name).into());
    with(|state| state.engine.cast(Some(target)));
    true
}

/// Plays here again.
pub(super) fn stop() {
    with(|state| state.engine.cast(None));
}

/// Another device took over, or this one again.
pub(super) fn changed(app: &App, target: Option<Target>) {
    if target.is_some() {
        usage::used("cast");
    }
    with(|state| {
        state.cast = target.map(|target| Cast {
            target,
            volume: None,
        });
    });
    show_name(app);
}

pub(super) fn show_name(app: &App) {
    let shown = with(|state| match state.elsewhere {
        None => Some((name(state).unwrap_or_default(), state.cast.is_some())),
        Some(_) => None,
    });
    let playback = app.global::<Playback>();
    let (name, casting) = shown.flatten().unzip();
    playback.set_casting(casting == Some(true));
    if let Some(name) = name {
        playback.set_device(name.into());
    }
}

pub(super) fn heard_volume(app: &App, volume: f32) {
    with(|state| {
        if let Some(cast) = &mut state.cast {
            cast.volume = Some(volume);
        }
    });
    let sheet = app.global::<Sheet>();
    if sheet.get_open() && menu::shows_devices() && is_casting() {
        sheet.set_volume(volume);
    }
}

pub(super) fn volume() -> Option<f32> {
    with(|state| state.cast.as_ref()?.volume).flatten()
}

pub(super) fn set_volume(volume: f32) {
    with(|state| {
        if let Some(cast) = &mut state.cast {
            cast.volume = Some(volume);
            state.engine.set_cast_volume(volume);
        }
    });
}
