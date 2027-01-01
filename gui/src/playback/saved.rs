//! Keeps the queue and the position between two starts.

use std::path::PathBuf;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use spotiplayer_player::{Command, Context, Item, Repeat};

use super::{is_episode, send, with};
use crate::{account, drama, platform};

/// How much of the queue survives a restart.
const MAX_SAVED: usize = 500;

/// What played last, to go on after a restart.
#[derive(Serialize, Deserialize)]
struct Saved {
    context: Context,
    items: Vec<Item>,
    position_ms: u32,
    repeat: Repeat,
}

fn path() -> PathBuf {
    platform::settings_path().with_file_name("playback.json")
}

/// Keeps what is playing for the next start.
pub fn save() {
    if with(|state| state.now.context.is_clip()) == Some(true) {
        return;
    }
    let there = with(|state| {
        let item = state.now.item.as_ref()?;
        let uri = item.uri.clone();
        Some((state.now.context.uri.clone(), uri, state.position_ms()))
    });
    if let Some(Some((context, uri, position))) = there {
        drama::keep(&context, &uri, position);
        if let Some(app) = with(|state| state.controller.app.upgrade()).flatten() {
            if app.get_open().uri == context.as_str() {
                drama::show(&app);
            }
        }
    }
    let saved = with(|state| {
        state.saved = Instant::now();
        if state.elsewhere.is_some() {
            return None;
        }
        let current = state.now.item.clone()?;
        if is_episode(&current.uri) {
            account::set_position(&current.uri, state.position_ms(), current.duration_ms);
        }
        let next = state.next.iter().take(MAX_SAVED).cloned();
        Some(Saved {
            context: state.now.context.clone(),
            items: std::iter::once(current).chain(next).collect(),
            position_ms: state.position_ms(),
            repeat: state.now.repeat,
        })
    });
    let Some(Some(saved)) = saved else { return };
    let write = || -> std::io::Result<()> {
        let new = path().with_extension("new");
        std::fs::write(&new, serde_json::to_vec(&saved)?)?;
        std::fs::rename(new, path())
    };
    if let Err(e) = write() {
        log::warn!("cannot save what is playing: {e}");
    }
}

pub(super) fn restore() {
    let saved = std::fs::read(path()).ok();
    let Some(saved) = saved.and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok()) else {
        return;
    };
    send(Command::Restore {
        context: saved.context,
        items: saved.items,
        start: 0,
        position_ms: saved.position_ms,
    });
    // The rest was saved in its shuffled order.
    send(Command::SetRepeat(saved.repeat));
}
