//! Stops the music after a while.

use std::time::{Duration, Instant};

use slint::{ComponentHandle, SharedString};
use spotiplayer_player::Command;

use super::{context_uri, current, send, whole, with};
use crate::{drama, App, Playback};

/// Stops the music later, or at the end of the track for 0 minutes. `None`
/// turns it off.
pub fn sleep(app: &App, minutes: Option<u64>) {
    if minutes.is_some() {
        crate::usage::used("sleep");
    }
    with(|state| {
        if let Some((_, cancel)) = state.sleep.take() {
            cancel.cancel();
        }
        state.sleep_at_end = false;
        state
            .engine
            .send(Command::StopAfterTrack(minutes == Some(0)));
        if let Some(minutes) = minutes.filter(|minutes| *minutes > 0) {
            let time = Duration::from_secs(minutes * 60);
            let engine = state.engine.clone();
            let after = state.controller.worker.handle();
            let ui = app.as_weak();
            let cancel = after.after(time, move || {
                // At once, as the window may be asleep in the background.
                engine.send(Command::Pause);
                let _ = ui.upgrade_in_event_loop(|_| {
                    if plays_elsewhere() {
                        send(Command::Pause);
                    }
                });
            });
            state.sleep = Some((Instant::now() + time, cancel));
        }
    });
    show_sleep(app);
}

/// Whether another device plays, which only knows play and pause.
pub fn plays_elsewhere() -> bool {
    with(|state| state.elsewhere.is_some()) == Some(true)
}

/// Whether a drama plays, which has an end of its own.
pub fn tells_story() -> bool {
    whole().is_some()
}

pub fn sleep_at_end(app: &App) {
    sleep(app, None);
    let last = context_uri()
        .zip(current())
        .is_some_and(|(context, item)| drama::is_last(&context, &item.uri));
    if last {
        return sleep(app, Some(0));
    }
    with(|state| state.sleep_at_end = true);
    show_sleep(app);
}

pub(super) fn show_sleep(app: &App) {
    let text = with(|state| {
        if state.sleep_at_end {
            return "Stops after this episode".to_string();
        }
        if state.now.stops_after_track {
            return "Stops after this track".to_string();
        }
        let left = state.sleep.as_ref().map(|(end, _)| {
            let left = end.saturating_duration_since(Instant::now());
            left.as_secs().div_ceil(60)
        });
        match left {
            Some(0) | None => {
                state.sleep = None;
                String::new()
            }
            Some(minutes) => format!("Stops in {minutes} min"),
        }
    });
    let text = SharedString::from(text.unwrap_or_default());
    let playback = app.global::<Playback>();
    if playback.get_sleep() != text {
        playback.set_sleep(text);
    }
}
