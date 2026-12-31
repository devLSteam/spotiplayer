//! What the debug mode shows about the song.

use spotiplayer_core::local::is_local;
use spotiplayer_core::youtube;
use spotiplayer_player::Status;

use super::{duration_ms, with, State};
use crate::debug::Facts;
use crate::platform;

fn time(ms: u32) -> String {
    let (seconds, tenths) = (ms / 1000, ms % 1000 / 100);
    format!("{}:{:02}.{tenths}", seconds / 60, seconds % 60)
}

/// Where the sound comes from.
fn source(state: &State) -> Option<String> {
    let item = state.now.item.as_ref()?;
    if item.file.is_some() {
        return Some("download".into());
    }
    if is_local(&item.uri) {
        return Some("local file".into());
    }
    if youtube::is(&item.uri) {
        return Some("YouTube Music".into());
    }
    let preferences = state.controller.preferences.lock().ok()?;
    let streaming = match platform::on_wifi() {
        true => preferences.streaming,
        false => preferences.mobile,
    };
    Some(format!("Spotify, up to {} kbit/s", streaming.kbps))
}

fn song(state: &State, facts: &mut Facts) {
    facts.push(("Song", String::new()));
    let Some(item) = &state.now.item else {
        facts.push(("State", "none".into()));
        return;
    };
    facts.push(("Title", item.title.clone()));
    facts.push(("Artist", item.artist.clone()));
    facts.push(("Album", item.album.clone()));
    facts.push(("Address", item.uri.clone()));
    facts.push(("Cover", item.cover_url.clone().unwrap_or_default()));
    let context = &state.now.context;
    facts.push(("From", format!("{} {}", context.kind, context.title)));
    facts.push(("Sound", String::new()));
    facts.push(("State", format!("{:?}", state.now.status)));
    let (at, length) = (state.position_ms(), duration_ms(&state.now));
    facts.push(("Position", format!("{} of {}", time(at), time(length))));
    if (state.now.speed - 1.0).abs() > 0.001 {
        facts.push(("Speed", format!("{:.2}×", state.now.speed)));
    }
    facts.push(("Source", source(state).unwrap_or_default()));
    let here = state.elsewhere.is_none();
    let place = if here {
        "this device"
    } else {
        "another device"
    };
    facts.push(("Plays on", place.into()));
    if here && state.now.status == Status::Playing {
        let latency = state.engine.watch().latency().as_millis();
        facts.push(("Latency", format!("{latency} ms")));
    }
    if state.sleep.is_some() {
        facts.push(("Sleep timer", "on".into()));
    }
    let queue = format!("{} next, {} queued", state.next.len(), state.queued);
    facts.push(("Queue", queue));
}

fn lyrics(state: &State, facts: &mut Facts) {
    facts.push(("Lyrics", String::new()));
    let sung = |line: &&spotiplayer_core::Line| !line.text.is_empty();
    let count = state.lyrics.iter().filter(sung).count();
    if count == 0 {
        facts.push(("State", "none".into()));
        return;
    }
    let synced = state.lyrics.iter().any(|line| line.start_ms.is_some());
    let kind = if synced { "synced" } else { "without times" };
    facts.push(("Lines", format!("{count}, {kind}")));
    if synced {
        let words = match state.timed {
            Some(0) => "estimated".into(),
            Some(real) => format!("from LRCLIB for {real} of {count} lines"),
            None => "estimated, not asked yet".into(),
        };
        facts.push(("Words", words));
    }
}

pub fn facts() -> Facts {
    with(|state| {
        let mut facts = Facts::new();
        song(state, &mut facts);
        lyrics(state, &mut facts);
        facts.retain(|(name, value)| {
            let title = matches!(*name, "Song" | "Sound" | "Lyrics");
            title || !value.trim().is_empty()
        });
        facts
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_times() {
        assert_eq!(time(0), "0:00.0");
        assert_eq!(time(61_250), "1:01.2");
    }
}
