//! Shuffle and Smart Shuffle.

use slint::ComponentHandle;
use spotiplayer_player::{Command, Context, Repeat};

use super::{send, with, with_controller};
use crate::{jam, smart, App, Playback};

pub(super) fn mix_into(context: Context, uris: &[String]) {
    if smart::fits(&context) {
        with(|state| state.mixing.clone_from(&context.uri));
        with_controller(|c| smart::mix(c, &context, uris));
    }
}

/// Suggestions for this list are still wanted.
pub fn is_smart(list: &str) -> bool {
    with(|state| {
        state.smart && !jam::is_guest() && state.elsewhere.is_none() && state.mixing == list
    }) == Some(true)
}

/// Off, on, and for playlists also with suggestions.
pub(super) fn next_shuffle(app: &App) {
    let Some((shuffle, smart, context, uris)) = with(|state| {
        let playing = state.now.item.iter().chain(&state.next);
        let uris: Vec<String> = playing
            .filter(|item| !item.suggested)
            .map(|item| item.uri.clone())
            .collect();
        let context = state.now.context.clone();
        let may = state.elsewhere.is_none() && smart::fits(&context);
        (state.now.shuffle, state.smart, may.then_some(context), uris)
    }) else {
        return;
    };
    match (shuffle, smart, context) {
        (false, ..) => send(Command::SetShuffle(true)),
        (true, false, Some(context)) => {
            crate::usage::used("smart_shuffle");
            with(|state| state.smart = true);
            app.set_notice("Smart Shuffle: with songs that fit".into());
            mix_into(context, &uris);
        }
        _ => {
            if smart {
                with(|state| state.smart = false);
                send(Command::Suggest(Vec::new()));
            }
            send(Command::SetShuffle(false));
        }
    }
    show_smart(app);
}

pub(super) fn show_smart(app: &App) {
    let smart = with(|state| {
        // Another device may have turned it off.
        if !state.now.shuffle && state.now.item.is_some() && state.elsewhere.is_none() {
            state.smart = false;
        }
        state.smart && state.elsewhere.is_none() && smart::fits(&state.now.context)
    });
    app.global::<Playback>().set_smart(smart == Some(true));
}

/// Shuffle and repeat.
pub fn modes() -> Option<(bool, Repeat)> {
    with(|state| (state.now.shuffle, state.now.repeat))
}
