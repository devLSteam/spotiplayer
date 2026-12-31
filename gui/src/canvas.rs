//! The moving pictures behind the big player.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::Thread;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer};
use spotiplayer_core::browse::Kind;
use spotiplayer_core::canvas::Canvas;

use crate::worker::Handle;
use crate::{artwork, platform, App, Controller, Playback};

/// How wide the pictures are at most; the screen makes them larger.
pub const WIDTH: u32 = 360;
const WEEK: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The least time between two pictures.
pub const GAP: Duration = Duration::from_millis(60);
/// How often to look whether the app is on screen again.
const AWAY: Duration = Duration::from_secs(2);
const MOST_BYTES: u64 = 100 * 1024 * 1024;

type Pixels = SharedPixelBuffer<Rgb8Pixel>;

/// Something that gives one picture after the other.
pub trait Pictures {
    /// The next picture and its place in the video, which starts over at its
    /// end.
    fn next(&mut self) -> Option<(Pixels, Duration)>;
}

/// The thread that draws, and what it is told.
struct Running {
    moving: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Thread,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.unpark();
    }
}

#[derive(Default)]
struct State {
    /// The song whose pictures are shown or asked for.
    uri: String,
    running: Option<Running>,
    /// For the debug mode.
    canvas: Option<Canvas>,
    /// How many pictures were shown, since when, and how large they are.
    shown: Option<(u32, Instant, (u32, u32))>,
    failed: Option<String>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Shows the pictures of this song, if there are any.
pub fn show(c: &Rc<Controller>, app: &App, uri: &str) {
    let playback = app.global::<Playback>();
    let wanted = {
        let settings = c.settings.borrow();
        settings.canvas && !settings.visualizer && playback.get_open()
    };
    if !wanted || Kind::of(uri) != Some(Kind::Track) || !app.get_signed_in() {
        hide(app);
        return;
    }
    if STATE.with_borrow(|state| state.uri == uri) {
        return;
    }
    hide(app);
    STATE.with_borrow_mut(|state| state.uri = uri.into());
    let (asked, uri, shared) = (uri.to_string(), uri.to_string(), c.worker.handle());
    c.worker.ask_kept(
        format!("canvas {uri}"),
        WEEK,
        move |source| async move { source.canvas(&asked).await },
        move |app, answer| {
            let new = STATE.with_borrow(|state| state.uri == uri && state.running.is_none());
            if let Some(canvas) = answer.ok().flatten().filter(|_| new) {
                STATE.with_borrow_mut(|state| state.canvas = Some(canvas.clone()));
                start(&shared, app, &uri, canvas);
            }
        },
    );
}

/// Ends it, as the player was closed or something else plays.
pub fn hide(app: &App) {
    STATE.set(State::default());
    let playback = app.global::<Playback>();
    playback.set_has_canvas(false);
    playback.set_canvas(Image::default());
}

/// For the debug mode.
pub fn facts() -> crate::debug::Facts {
    STATE.with_borrow_mut(|state| {
        let mut facts = vec![("Canvas", String::new())];
        let Some(canvas) = &state.canvas else {
            facts.push(("State", "none".into()));
            return facts;
        };
        let kind = if canvas.moving { "video" } else { "picture" };
        facts.push(("Kind", kind.into()));
        facts.push(("Address", canvas.url.clone()));
        if let Some((count, since, (width, height))) = state.shown {
            facts.push(("Size", format!("{width} × {height}")));
            if canvas.moving {
                let fps = f64::from(count) / since.elapsed().as_secs_f64().max(0.1);
                facts.push(("Frames", format!("{fps:.0} fps")));
            }
            state.shown = Some((0, Instant::now(), (width, height)));
        }
        if let Some(error) = &state.failed {
            facts.push(("Error", error.clone()));
        }
        facts
    })
}

/// They stand still along with the music.
pub fn set_moving(moving: bool) {
    STATE.with_borrow(|state| {
        if let Some(running) = &state.running {
            running.moving.store(moving, Ordering::Relaxed);
            running.thread.unpark();
        }
    });
}

fn start(shared: &Handle, app: &App, uri: &str, canvas: Canvas) {
    let moving = Arc::new(AtomicBool::new(app.global::<Playback>().get_playing()));
    let stop = Arc::new(AtomicBool::new(false));
    let (uri, shared) = (uri.to_string(), shared.clone());
    let (is_moving, stopped) = (moving.clone(), stop.clone());
    let draw = move || {
        let show = |pixels: Pixels| {
            let uri = uri.clone();
            shared.run(move |app| {
                if STATE.with_borrow(|state| state.uri != uri) {
                    return;
                }
                let playback = app.global::<Playback>();
                if playback.get_open() {
                    STATE.with_borrow_mut(|state| {
                        let size = (pixels.width(), pixels.height());
                        let (count, since, _) = state.shown.unwrap_or((0, Instant::now(), size));
                        state.shown = Some((count + 1, since, size));
                    });
                    playback.set_canvas(Image::from_rgb8(pixels));
                    playback.set_has_canvas(true);
                } else {
                    hide(app);
                }
            });
        };
        if let Err(e) = play(&canvas, &is_moving, &stopped, show) {
            log::warn!("no moving pictures: {e}");
            let uri = uri.clone();
            shared.run(move |_| {
                STATE.with_borrow_mut(|state| {
                    if state.uri == uri {
                        state.failed = Some(e);
                    }
                });
            });
        }
    };
    match std::thread::Builder::new()
        .name("canvas".into())
        .spawn(draw)
    {
        Ok(thread) => STATE.with_borrow_mut(|state| {
            state.running = Some(Running {
                moving,
                stop,
                thread: thread.thread().clone(),
            });
        }),
        Err(e) => log::warn!("cannot show moving pictures: {e}"),
    }
}

/// Loads and draws until it is stopped. Blocking.
fn play(
    canvas: &Canvas,
    moving: &AtomicBool,
    stopped: &AtomicBool,
    show: impl Fn(Pixels),
) -> Result<(), String> {
    let error = |e: spotiplayer_core::Error| e.to_string();
    if !canvas.moving {
        show(artwork::load(&canvas.url, WIDTH * 2).map_err(error)?.pixels);
        return Ok(());
    }
    let mut pictures: Box<dyn Pictures> = if canvas.url.starts_with("demo:") {
        Box::new(crate::demo::Waves::default())
    } else {
        let dir = platform::settings_path().with_file_name("canvas");
        let file = artwork::cached(&dir, &canvas.url, 0).with_extension("mp4");
        if !file.is_file() {
            let bytes = spotiplayer_core::fetch_image(&canvas.url).map_err(error)?;
            let new = file.with_extension("new");
            let written = std::fs::create_dir_all(&dir)
                .and_then(|()| std::fs::write(&new, bytes))
                .and_then(|()| std::fs::rename(&new, &file));
            written.map_err(|e| e.to_string())?;
            artwork::tidy(&dir, &[], MOST_BYTES);
        }
        platform::open_video(&file, WIDTH)?
    };
    draw(
        pictures.as_mut(),
        moving,
        stopped,
        show,
        platform::may_animate,
    );
    Ok(())
}

fn draw(
    pictures: &mut dyn Pictures,
    moving: &AtomicBool,
    stopped: &AtomicBool,
    show: impl Fn(Pixels),
    may_animate: impl Fn() -> bool,
) {
    /// Seeing whether the app is on screen costs a little.
    const CHECK: Duration = Duration::from_secs(1);
    let stop = || stopped.load(Ordering::Relaxed);
    let mut checked: Option<Instant> = None;
    // Which moment is the start of the video.
    let mut began: Option<Instant> = None;
    let (mut last, mut first) = (Duration::ZERO, true);
    while !stop() {
        // The first one is shown in any case.
        if !first && !moving.load(Ordering::Relaxed) {
            began = None;
            std::thread::park();
            continue;
        }
        if checked.is_none_or(|time| time.elapsed() > CHECK) {
            if !may_animate() {
                began = None;
                std::thread::park_timeout(AWAY);
                continue;
            }
            checked = Some(Instant::now());
        }
        let Some((pixels, time)) = pictures.next() else {
            return;
        };
        let now = Instant::now();
        let due = match began.filter(|_| time > last) {
            Some(began) => began + time,
            None if first => now,
            None => now + GAP,
        };
        // Late ones do not hurry to catch up.
        began = due.max(now).checked_sub(time);
        while !stop() {
            let left = due.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::park_timeout(left);
        }
        if stop() {
            return;
        }
        (last, first) = (time, false);
        show(pixels);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// Three pictures, 20 ms apart, over and over.
    struct Short(u32);

    impl Pictures for Short {
        fn next(&mut self) -> Option<(Pixels, Duration)> {
            let time = Duration::from_millis(u64::from(self.0 % 3) * 20);
            self.0 += 1;
            Some((Pixels::new(1, 1), time))
        }
    }

    #[test]
    fn draws_in_time_and_starts_over() {
        let (moving, stopped) = (AtomicBool::new(true), AtomicBool::new(false));
        let (shown, start) = (Cell::new(0), Instant::now());
        let show = |_| {
            shown.set(shown.get() + 1);
            stopped.store(shown.get() == 6, Ordering::Relaxed);
        };
        draw(&mut Short(0), &moving, &stopped, show, || true);
        assert_eq!(shown.get(), 6);
        // Twice two steps and the way back to the start.
        assert!(start.elapsed() >= Duration::from_millis(4 * 20) + GAP);
    }

    #[test]
    fn stands_still_with_the_music() {
        let moving = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let (is_moving, stop) = (moving.clone(), stopped.clone());
        let (send, shown) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let show = |_| send.send(()).unwrap();
            draw(&mut Short(0), &is_moving, &stop, show, || true);
        });
        let soon = Duration::from_secs(5);
        shown.recv_timeout(soon).unwrap();
        assert!(shown.recv_timeout(Duration::from_millis(100)).is_err());
        moving.store(true, Ordering::Relaxed);
        thread.thread().unpark();
        shown.recv_timeout(soon).unwrap();
        stopped.store(true, Ordering::Relaxed);
        thread.thread().unpark();
        thread.join().unwrap();
    }
}
