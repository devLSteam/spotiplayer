//! The words of the song, and which of them are sung now.

use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use spotiplayer_core::browse::Kind;
use spotiplayer_core::local::is_local;
use spotiplayer_core::{time_words, youtube, Line, Word};
use spotiplayer_player::{Item, Status};

use super::about::MONTH;
use super::{current, watch, with, with_controller};
use crate::{platform, widgets, App, Controller, Playback, SungWord};

/// The widget shows the words without the big player.
pub fn show_lyrics_outside(c: &Rc<Controller>, app: &App) {
    if let Some(item) = current().filter(|_| platform::has_lyrics_widget()) {
        load_lyrics(c, app, &item);
    }
}

pub(super) fn load_lyrics(c: &Rc<Controller>, app: &App, item: &Item) {
    let playback = app.global::<Playback>();
    let new = with(|state| {
        let new = state.lyrics_of != item.uri;
        if new {
            state.lyrics_of.clone_from(&item.uri);
            state.lyrics.clear();
            state.words_of.clear();
            state.timed = None;
        }
        new
    });
    if new != Some(true) {
        load_words(c, app);
        return;
    }
    playback.set_lyrics(ModelRc::default());
    playback.set_lyrics_words(ModelRc::default());
    playback.set_lyrics_line(-1);
    if Kind::of(&item.uri) != Some(Kind::Track) && !is_local(&item.uri) {
        playback.set_show_lyrics(false);
        return;
    }
    if !app.get_signed_in() && !youtube::is(&item.uri) {
        return;
    }
    let (asked, wanted) = (item.uri.clone(), item.uri.clone());
    c.worker.ask_kept(
        format!("lyrics {asked}"),
        MONTH,
        move |source| async move { source.lyrics(&asked).await },
        move |app, answer| {
            let failed = answer.is_err();
            let mut lines = answer.ok().flatten().unwrap_or_default();
            let current = with(|state| {
                let current = state.lyrics_of == wanted;
                if current {
                    state.lyrics.clone_from(&lines);
                    // They belong to the old lines.
                    state.words_of.clear();
                    state.timed = None;
                }
                if current && failed {
                    // Asks again when the player opens.
                    state.lyrics_of.clear();
                }
                current
            });
            if current != Some(true) {
                return;
            }
            let playback = app.global::<Playback>();
            playback.set_lyrics_synced(lines.iter().any(|line| line.start_ms.is_some()));
            let words: Vec<SharedString> = lines.iter().map(|l| l.text.as_str().into()).collect();
            if words.is_empty() {
                playback.set_show_lyrics(false);
            }
            playback.set_lyrics_words(shown(time_words(&mut lines, &[]).0));
            playback.set_lyrics(ModelRc::new(VecModel::from(words)));
            show_line(app);
            widgets::publish();
            with_controller(|c| load_words(c, app));
        },
    );
}

/// Asks when each word is really sung, once the lines are there. Until then it
/// is guessed.
fn load_words(c: &Rc<Controller>, app: &App) {
    if !c.settings.borrow().lively_lyrics || !app.global::<Playback>().get_open() {
        return;
    }
    let wanted = with(|state| {
        let synced = state.lyrics.iter().any(|line| line.start_ms.is_some());
        if !synced || state.words_of == state.lyrics_of {
            return None;
        }
        state.words_of.clone_from(&state.lyrics_of);
        Some((state.lyrics_of.clone(), state.lyrics.clone()))
    });
    let Some((uri, lines)) = wanted.flatten() else {
        return;
    };
    let asked = uri.clone();
    c.worker.ask_kept(
        format!("words {uri}"),
        MONTH,
        move |source| async move { source.sung_words(&asked, lines).await },
        move |app, answer| {
            let words = with(|state| {
                if state.lyrics_of != uri {
                    return None;
                }
                let Ok(sung) = &answer else {
                    // Asks again when the player opens.
                    state.words_of.clear();
                    return None;
                };
                let (words, real) = time_words(&mut state.lyrics, sung);
                state.timed = Some(real);
                (real > 0).then_some(words)
            });
            if let Some(words) = words.flatten() {
                app.global::<Playback>().set_lyrics_words(shown(words));
                show_line(app);
            }
        },
    );
}

/// The words run on for that long after a look at the position, in milliseconds.
/// The next look comes earlier, so they never stand still.
const AHEAD_MS: f32 = 300.0;

/// The last line that has begun.
pub fn line_at(lines: &[Line], position_ms: u32) -> i32 {
    let begun = |line: &Line| line.start_ms.is_some_and(|start| start <= position_ms);
    lines.partition_point(begun) as i32 - 1
}

pub fn shown(lines: Vec<Vec<Word>>) -> ModelRc<ModelRc<SungWord>> {
    let word = |word: Word| SungWord {
        text: word.text.into(),
        spaced: word.spaced,
        start: word.start_ms as i32,
        length: word.length_ms as i32,
    };
    let line = |words: Vec<Word>| {
        let words: Vec<_> = words.into_iter().map(word).collect();
        ModelRc::new(VecModel::from(words))
    };
    let all: Vec<_> = lines.into_iter().map(line).collect();
    ModelRc::new(VecModel::from(all))
}

/// How much later the song is heard than the player says, in milliseconds.
pub(super) fn late_ms() -> i32 {
    let output = watch(|watch| watch.latency().as_millis() as i32);
    let lag = with(|state| state.controller.settings.borrow().lag_ms);
    // Another device tells itself where it is.
    output.map_or(0, |output| output + lag.unwrap_or(0))
}

pub(super) fn show_line(app: &App) {
    let playback = app.global::<Playback>();
    if !playback.get_open() {
        return;
    }
    let late = late_ms();
    let shown = with(|state| {
        let heard = state.position_ms().saturating_add_signed(-late);
        // A little early, as reading takes its time.
        let line = line_at(&state.lyrics, heard + 150);
        let playing = state.now.status == Status::Playing;
        let ahead = if playing {
            AHEAD_MS * state.now.speed
        } else {
            0.0
        };
        (line, heard as i32 + ahead as i32)
    });
    let (line, ms) = shown.unwrap_or((-1, 0));
    playback.set_lyrics_ms(ms);
    if playback.get_lyrics_line() != line {
        playback.set_lyrics_line(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_words() {
        let line = |start_ms| Line {
            start_ms: Some(start_ms),
            text: String::new(),
        };
        let lines = [line(1000), line(2000)];
        let at = [0, 1000, 1999, 9999].map(|position| line_at(&lines, position));
        assert_eq!(at, [-1, 0, 0, 1]);
        assert_eq!(line_at(&[Line::default()], 5), -1);
    }
}
