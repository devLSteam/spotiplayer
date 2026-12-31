//! The words of the song, and which of them are sung now.

use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use spotiplayer_core::browse::Kind;
use spotiplayer_core::local::is_local;
use spotiplayer_core::{guess_words, youtube, Line, Word};
use spotiplayer_player::{Item, Status};

use super::about::MONTH;
use super::{current, with};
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
        }
        new
    });
    if new != Some(true) {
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
            let lines = answer.ok().flatten().unwrap_or_default();
            let current = with(|state| {
                let current = state.lyrics_of == wanted;
                if current {
                    state.lyrics.clone_from(&lines);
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
            playback.set_lyrics_words(words_of(&lines));
            playback.set_lyrics(ModelRc::new(VecModel::from(words)));
            show_line(app);
            widgets::publish();
        },
    );
}

/// How often the lyrics page asks for the position, in milliseconds.
const TICK_MS: i32 = 200;

/// The last line that has begun.
fn line_at(lines: &[Line], position_ms: u32) -> i32 {
    let begun = |line: &Line| line.start_ms.is_some_and(|start| start <= position_ms);
    lines.partition_point(begun) as i32 - 1
}

/// The words of all lines with their estimated times.
fn words_of(lines: &[Line]) -> ModelRc<ModelRc<SungWord>> {
    let word = |word: Word| SungWord {
        text: word.text.into(),
        spaced: word.spaced,
        start: word.start_ms as i32,
        length: word.length_ms as i32,
    };
    let of_line = |(index, line): (usize, &Line)| {
        let next = lines.get(index + 1).and_then(|next| next.start_ms);
        let length = next
            .zip(line.start_ms)
            .map(|(next, start)| next.saturating_sub(start));
        let words = guess_words(&line.text, length).into_iter().map(word);
        ModelRc::new(VecModel::from(words.collect::<Vec<_>>()))
    };
    let all: Vec<_> = lines.iter().enumerate().map(of_line).collect();
    ModelRc::new(VecModel::from(all))
}

pub(super) fn show_line(app: &App) {
    let playback = app.global::<Playback>();
    if !playback.get_open() {
        return;
    }
    // A little early, as reading takes its time.
    let line = with(|state| line_at(&state.lyrics, state.position_ms() + 150));
    let line = line.unwrap_or(-1);
    let begun = usize::try_from(line).unwrap_or(usize::MAX);
    let ms = with(|state| {
        let start = state.lyrics.get(begun)?.start_ms?;
        let now = state.position_ms().saturating_sub(start) as i32;
        let playing = state.now.status == Status::Playing;
        Some(if playing { now + TICK_MS } else { now })
    });
    playback.set_lyrics_ms(ms.flatten().unwrap_or(0));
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
