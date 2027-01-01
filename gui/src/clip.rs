//! The part of a song that is heard with a note, and its words. What played
//! before waits for that long. UI thread only.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model};
use spotiplayer_core::notes::CLIP_MS;
use spotiplayer_core::{time_words, Line, Word};
use spotiplayer_player::Item;

use crate::notes::Song;
use crate::playback::{self, LYRICS_STAY};
use crate::{App, Controller, NotePage, Notes};

const TICK: Duration = Duration::from_millis(100);
/// The words run on for that long after a tick, which is longer than until the
/// next one.
const AHEAD_MS: u32 = 150;
/// The user still moves the slider.
const SETTLED: Duration = Duration::from_millis(300);
/// The player does not have it.
const LOST: Duration = Duration::from_secs(3);

/// Later than every word.
const AFTER_ALL: f32 = 1e9;

#[derive(Default)]
struct Words {
    uri: String,
    lines: Vec<Line>,
    words: Vec<Vec<Word>>,
    /// The line on screen.
    shown: Option<i32>,
}

struct Playing {
    uri: String,
    start_ms: u32,
    /// The player was seen in this part.
    begun: bool,
    since: Instant,
    /// Where to go once the slider rests.
    moved: Option<Instant>,
    page: NotePage,
}

thread_local! {
    static WORDS: RefCell<Words> = RefCell::default();
    static PLAYING: RefCell<Option<Playing>> = const { RefCell::new(None) };
    /// Where the part begins.
    static START: Cell<u32> = const { Cell::new(0) };
    static TIMER: slint::Timer = slint::Timer::default();
}

/// Shows the words of this song at this place, or none without a song.
pub fn show(c: &Rc<Controller>, app: &App, song: Option<&Song>, start_ms: u32) {
    let uri = song.map_or("", |song| song.entry.uri.as_str());
    let new = WORDS.with_borrow_mut(|words| {
        let new = words.uri != uri;
        if new {
            *words = Words {
                uri: uri.into(),
                ..Default::default()
            };
        }
        new
    });
    if new && !uri.is_empty() {
        load(c, uri);
    }
    if !is_playing() {
        rest(app, start_ms);
    }
}

fn load(c: &Rc<Controller>, uri: &str) {
    let (asked, wanted) = (uri.to_string(), uri.to_string());
    c.worker.ask_kept(
        format!("lyrics {uri}"),
        LYRICS_STAY,
        move |source| async move { source.lyrics(&asked).await },
        move |app, answer| {
            let mut lines: Vec<Line> = answer.ok().flatten().unwrap_or_default();
            // Without times nobody knows which line it is.
            if lines.iter().any(|line| line.start_ms.is_none()) {
                lines.clear();
            }
            let current = WORDS.with_borrow_mut(|words| {
                let current = words.uri == wanted && words.lines.is_empty() && !lines.is_empty();
                if current {
                    words.words = time_words(&mut lines.clone(), &[]).0;
                    words.lines.clone_from(&lines);
                    words.shown = None;
                }
                current
            });
            if !current {
                return;
            }
            refresh(app);
            playback::with_controller(|c| load_times(c, &wanted, lines));
        },
    );
}

/// When each word is really sung. Until then it is guessed.
fn load_times(c: &Rc<Controller>, uri: &str, lines: Vec<Line>) {
    let (asked, wanted) = (uri.to_string(), uri.to_string());
    c.worker.ask_kept(
        format!("words {uri}"),
        LYRICS_STAY,
        move |source| async move { source.sung_words(&asked, lines).await },
        move |app, answer| {
            let Ok(sung) = answer else { return };
            let better = WORDS.with_borrow_mut(|words| {
                if words.uri != wanted {
                    return false;
                }
                let (timed, real) = time_words(&mut words.lines, &sung);
                if real > 0 {
                    words.words = timed;
                    words.shown = None;
                }
                real > 0
            });
            if better {
                refresh(app);
            }
        },
    );
}

fn is_playing() -> bool {
    PLAYING.with_borrow(Option::is_some)
}

fn refresh(app: &App) {
    let start = PLAYING.with_borrow(|playing| playing.as_ref().map(|p| p.start_ms));
    match start {
        Some(_) => tick(app),
        None => rest(app, START.get()),
    }
}

/// Without sound, the first line of the part is there as a whole.
fn rest(app: &App, start_ms: u32) {
    let ui = app.global::<Notes>();
    START.set(start_ms);
    ui.set_clip_playing(false);
    ui.set_clip_loading(false);
    ui.set_clip_progress(0.0);
    let line = WORDS.with_borrow(|words| first_line(&words.lines, start_ms));
    show_line(app, line);
    ui.set_lyric_ms(AFTER_ALL);
}

/// The line that is sung at the start, or the first one after that.
fn first_line(lines: &[Line], start_ms: u32) -> i32 {
    let at = playback::line_at(lines, start_ms);
    let sung = |n: i32| {
        let line = usize::try_from(n).ok().and_then(|n| lines.get(n));
        line.is_some_and(|line| !line.text.is_empty())
    };
    let end = start_ms.saturating_add(CLIP_MS);
    (at..=playback::line_at(lines, end))
        .find(|n| sung(*n))
        .unwrap_or(at)
}

fn show_line(app: &App, line: i32) {
    let ui = app.global::<Notes>();
    WORDS.with_borrow_mut(|words| {
        ui.set_has_lyrics(!words.lines.is_empty());
        if words.shown == Some(line) {
            return;
        }
        words.shown = Some(line);
        let line = usize::try_from(line)
            .ok()
            .and_then(|n| words.words.get(n).cloned());
        let shown = playback::shown_words(vec![line.unwrap_or_default()]);
        ui.set_lyric(shown.row_data(0).unwrap_or_default());
    });
}

fn to_item(song: &Song) -> Item {
    Item {
        uri: song.entry.uri.clone(),
        title: song.entry.title.clone(),
        artist: song.entry.subtitle.clone(),
        cover_url: song.entry.cover_url.clone(),
        duration_ms: song.duration_ms,
        file: crate::library::file(&song.entry.uri),
        ..Default::default()
    }
}

/// Plays this part. Returns false if the music must not be disturbed.
pub fn play(app: &App, song: &Song, start_ms: u32) -> bool {
    if !playback::play_clip(to_item(song), start_ms) {
        return false;
    }
    crate::usage::used("notes");
    let ui = app.global::<Notes>();
    START.set(start_ms);
    ui.set_clip_playing(true);
    ui.set_clip_loading(true);
    PLAYING.set(Some(Playing {
        uri: song.entry.uri.clone(),
        start_ms,
        begun: false,
        since: Instant::now(),
        moved: None,
        page: ui.get_page(),
    }));
    let weak = app.as_weak();
    TIMER.with(|timer| {
        timer.start(slint::TimerMode::Repeated, TICK, move || {
            if let Some(app) = weak.upgrade() {
                tick(&app);
            }
        });
    });
    true
}

/// The music from before goes on.
pub fn stop(app: &App) {
    if is_playing() {
        playback::end_clip();
        over(app);
    }
}

pub fn toggle(app: &App, song: &Song, start_ms: u32) {
    if is_playing() {
        stop(app);
    } else if !play(app, song, start_ms) {
        let text = "Not while you listen together or on another device";
        app.global::<Notes>().set_problem(text.into());
    }
}

/// The user moves the start.
pub fn move_to(app: &App, start_ms: u32) {
    let playing = PLAYING.with_borrow_mut(|playing| {
        let playing = playing.as_mut()?;
        playing.start_ms = start_ms;
        playing.moved = Some(Instant::now());
        Some(())
    });
    match playing {
        Some(()) => tick(app),
        None => rest(app, start_ms),
    }
}

fn over(app: &App) {
    PLAYING.set(None);
    TIMER.with(slint::Timer::stop);
    rest(app, START.get());
}

enum Next {
    Wait,
    Go(u32),
    Show(u32),
    /// Whether the player still has it.
    End(bool),
}

fn next(playing: &mut Playing, there: Option<(bool, u32)>, now: Instant) -> Next {
    if let Some(moved) = playing.moved {
        if now.duration_since(moved) < SETTLED {
            return Next::Wait;
        }
        playing.moved = None;
        playing.begun = false;
        playing.since = now;
        return Next::Go(playing.start_ms);
    }
    let end = playing.start_ms.saturating_add(CLIP_MS);
    match there {
        // Somebody else ended it, or it could not be played.
        None if playing.begun => Next::End(false),
        None if now.duration_since(playing.since) > LOST => Next::End(true),
        None => Next::Wait,
        Some((_, at)) if playing.begun && at >= end => Next::End(true),
        // Still at where it was before.
        Some((_, at)) if at >= end => Next::Wait,
        Some((heard, at)) => {
            playing.begun = true;
            match heard {
                true => Next::Show(at.max(playing.start_ms)),
                false => Next::Wait,
            }
        }
    }
}

fn tick(app: &App) {
    let ui = app.global::<Notes>();
    let uri = PLAYING.with_borrow(|playing| playing.as_ref().map(|p| p.uri.clone()));
    let there = uri.and_then(|uri| playback::clip(&uri));
    let (open, page) = (ui.get_open(), ui.get_page());
    let found = PLAYING.with_borrow_mut(|playing| {
        let playing = playing.as_mut()?;
        if !open || page != playing.page {
            return Some((Next::End(true), playing.start_ms));
        }
        let next = next(playing, there, Instant::now());
        Some((next, playing.start_ms))
    });
    let Some((next, start_ms)) = found else {
        return;
    };
    match next {
        Next::Wait => {
            ui.set_clip_loading(true);
            ui.set_clip_progress(0.0);
            let line = WORDS.with_borrow(|words| first_line(&words.lines, start_ms));
            show_line(app, line);
        }
        Next::Go(to) => {
            START.set(to);
            playback::seek_clip(to);
        }
        Next::Show(at) => {
            ui.set_clip_loading(false);
            ui.set_clip_progress((at - start_ms) as f32 / CLIP_MS as f32);
            let line = WORDS.with_borrow(|words| playback::line_at(&words.lines, at + 100));
            show_line(app, line);
            ui.set_lyric_ms((at + AHEAD_MS) as f32);
        }
        Next::End(there) => {
            if there {
                playback::end_clip();
            }
            over(app);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plays_thirty_seconds() {
        let now = Instant::now();
        let mut playing = Playing {
            uri: String::new(),
            start_ms: 10_000,
            begun: false,
            since: now,
            moved: None,
            page: NotePage::Friend,
        };
        assert!(matches!(next(&mut playing, None, now), Next::Wait));
        let mut at = |ms| next(&mut playing, Some((true, ms)), now);
        // What the delay of the speakers takes away is not before the start.
        assert!(matches!(at(9_900), Next::Show(10_000)));
        assert!(matches!(at(39_999), Next::Show(39_999)));
        assert!(matches!(at(40_000), Next::End(true)));
        assert!(matches!(next(&mut playing, None, now), Next::End(false)));
    }

    #[test]
    fn goes_on_when_the_slider_rests() {
        let now = Instant::now();
        let mut playing = Playing {
            uri: String::new(),
            start_ms: 60_000,
            begun: true,
            since: now,
            moved: Some(now),
            page: NotePage::Write,
        };
        let there = Some((true, 95_000));
        assert!(matches!(next(&mut playing, there, now), Next::Wait));
        let later = now + SETTLED;
        assert!(matches!(next(&mut playing, there, later), Next::Go(60_000)));
        // The player takes a moment to get there.
        assert!(matches!(next(&mut playing, there, later), Next::Wait));
        let there = Some((true, 60_050));
        assert!(matches!(
            next(&mut playing, there, later),
            Next::Show(60_050)
        ));
    }

    #[test]
    fn looks_for_the_first_words() {
        let line = |start_ms, text: &str| Line {
            start_ms: Some(start_ms),
            text: text.into(),
        };
        let lines = [line(0, ""), line(5000, "One"), line(90_000, "Two")];
        assert_eq!(first_line(&lines, 0), 1);
        assert_eq!(first_line(&lines, 6000), 1);
        assert_eq!(first_line(&lines[..1], 0), 0);
        assert_eq!(first_line(&[], 0), -1);
    }
}
