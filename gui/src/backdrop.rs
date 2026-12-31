//! The colors of the cover behind the big lyrics, slowly moving. Phones let the
//! graphics card do that. Computers draw without it, so here a thread makes
//! pictures as large as the window, which only has to copy them.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer};

use crate::screen::Screen;
use crate::worker::Handle;
use crate::{App, Backdrops, Controller, Playback};

type Pixels = SharedPixelBuffer<Rgb8Pixel>;

/// The thread ends if nobody asked for that long.
const IDLE: Duration = Duration::from_secs(30);
/// The colors are that wide before they are made as large as the window. There
/// is nothing small in them.
const WIDTH: usize = 96;
/// The cover is larger than the window by this, so it has room to move.
const LARGER: f32 = 1.5;
/// Steps for each second, see [`places`].
const SPEED: f32 = 0.06;

/// What the next picture is made from.
#[derive(Clone)]
struct Look {
    colors: Pixels,
    step: f32,
    /// In pixels of the screen.
    size: (u32, u32),
    light: bool,
}

#[derive(Default)]
struct State {
    thread: Option<SyncSender<Look>>,
    /// What the last picture was made from.
    colors: Option<(Image, Pixels)>,
    size: (u32, u32),
    light: bool,
    step: f32,
    at: Option<Instant>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Where the two layers are at this step, each from 0 to 1 of the room they
/// have.
fn places(step: f32) -> [(f32, f32); 2] {
    let turn = |degrees: f32| (step * degrees).to_radians();
    [
        (0.5 + 0.5 * turn(110.0).sin(), 0.5 + 0.5 * turn(75.0).cos()),
        (
            0.5 - 0.5 * (turn(80.0) + 40f32.to_radians()).sin(),
            0.5 - 0.5 * turn(120.0).cos(),
        ),
    ]
}

/// The color at a place, each from 0 to 1.
fn color(colors: &Pixels, (x, y): (f32, f32)) -> [f32; 3] {
    let (width, height) = (colors.width() as usize, colors.height() as usize);
    let pixels = colors.as_slice();
    let between = |at: f32, length: usize| {
        let at = (at * length as f32 - 0.5).clamp(0.0, (length - 1) as f32);
        let one = at as usize;
        (one, (one + 1).min(length - 1), at - one as f32)
    };
    let (left, right, across) = between(x, width);
    let (above, below, down) = between(y, height);
    let mix = |a: Rgb8Pixel, b: Rgb8Pixel, part: f32| {
        let mix = |a: u8, b: u8| f32::from(a) + (f32::from(b) - f32::from(a)) * part;
        [mix(a.r, b.r), mix(a.g, b.g), mix(a.b, b.b)]
    };
    let row = |y: usize| mix(pixels[y * width + left], pixels[y * width + right], across);
    let (above, below) = (row(above), row(below));
    [0, 1, 2].map(|i| above[i] + (below[i] - above[i]) * down)
}

/// All layers in one small picture.
fn paint(look: &Look) -> Vec<[u8; 3]> {
    if look.colors.width() == 0 || look.colors.height() == 0 {
        return Vec::new();
    }
    let (width, height) = (look.size.0.max(1) as f32, look.size.1.max(1) as f32);
    let rows = (WIDTH as f32 * height / width).ceil().max(2.0) as usize;
    let side = width.max(height) * LARGER;
    let cell = width / WIDTH as f32;
    // Text has to be readable on it.
    let (ground, shade) = if look.light { (255.0, 0.7) } else { (0.0, 0.4) };
    let places = places(look.step);
    let mut small = Vec::with_capacity(WIDTH * rows);
    for row in 0..rows {
        for column in 0..WIDTH {
            let x = (column as f32 + 0.5) * cell;
            let y = (row as f32 + 0.5) * cell;
            let [a, b] = places.map(|(right, down)| {
                let x = x + (side - width) * right;
                let y = y + (side - height) * down;
                color(&look.colors, (x / side, y / side))
            });
            small.push([0, 1, 2].map(|i| {
                let both = (a[i] + b[i]) / 2.0;
                (both + (ground - both) * shade) as u8
            }));
        }
    }
    small
}

fn run(looks: &Receiver<Look>, show: impl Fn(Pixels), over: impl Fn()) {
    let screen = Screen::default();
    loop {
        match looks.recv_timeout(IDLE) {
            Ok(look) => show(screen.enlarge(&paint(&look), WIDTH, look.size, false)),
            Err(RecvTimeoutError::Timeout) => return over(),
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn start(shared: Handle) -> Option<SyncSender<Look>> {
    // Whoever is late leaves some out instead of falling behind.
    let (send, looks) = sync_channel(1);
    let ended = shared.clone();
    let show = move |pixels| {
        shared.run(move |app| {
            app.global::<Backdrops>()
                .set_picture(Image::from_rgb8(pixels));
        });
    };
    let over = move || {
        ended.run(|app| {
            // It takes some megabytes. While the music pauses it is still seen.
            if !app.global::<Playback>().get_show_lyrics() {
                app.global::<Backdrops>().set_picture(Image::default());
                STATE.set(State::default());
            }
        });
    };
    let thread = std::thread::Builder::new().name("backdrop".into());
    match thread.spawn(move || run(&looks, show, over)) {
        Ok(_) => Some(send),
        Err(e) => {
            log::warn!("cannot draw behind the lyrics: {e}");
            None
        }
    }
}

/// Asks for the next picture, if something moves or changed.
fn tick(c: &Rc<Controller>, app: &App, size: (u32, u32), light: bool) {
    let playback = app.global::<Playback>();
    let (image, moves) = (playback.get_backdrop(), playback.get_playing());
    STATE.with_borrow_mut(|state| {
        let now = Instant::now();
        let since = state.at.replace(now).map_or(Duration::ZERO, |at| now - at);
        let same = state.colors.as_ref().is_some_and(|(old, _)| *old == image);
        if same && !moves && state.size == size && state.light == light {
            return;
        }
        if !same {
            let Some(colors) = image.to_rgb8() else {
                return;
            };
            state.colors = Some((image, colors));
        }
        if moves {
            // After a pause it goes on where it was.
            state.step += since.as_secs_f32().min(0.1) * SPEED;
        }
        (state.size, state.light) = (size, light);
        if state.thread.is_none() {
            state.thread = start(c.worker.handle());
        }
        let (Some(thread), Some((_, colors))) = (&state.thread, &state.colors) else {
            return;
        };
        let look = Look {
            colors: colors.clone(),
            step: state.step,
            size,
            light,
        };
        match thread.try_send(look) {
            Ok(()) => {}
            // Asks again, also if nothing moves.
            Err(TrySendError::Full(_)) => state.size = (0, 0),
            Err(TrySendError::Disconnected(_)) => {
                state.size = (0, 0);
                state.thread = None;
            }
        }
    });
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let backdrops = app.global::<Backdrops>();
    backdrops.set_drawn(cfg!(not(target_os = "android")));
    on!(
        backdrops.on_tick,
        controller,
        |c, app, width, height, light| {
            let pixels = |length: f32| length.round().max(0.0) as u32;
            tick(&c, &app, (pixels(width), pixels(height)), light)
        }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(step: f32, light: bool) -> Look {
        let mut colors = Pixels::new(48, 48);
        for (n, pixel) in colors.make_mut_slice().iter_mut().enumerate() {
            *pixel = Rgb8Pixel::new((n % 48 * 5) as u8, (n / 48 * 5) as u8, 90);
        }
        Look {
            colors,
            step,
            size: (640, 360),
            light,
        }
    }

    #[test]
    fn moves_without_jumps() {
        // What is between two pictures at 20 for each second.
        let next = SPEED / 20.0;
        for n in 0..200 {
            let step = n as f32 * 0.37;
            let (one, two) = (paint(&look(step, false)), paint(&look(step + next, false)));
            let most = one.iter().flatten().zip(two.iter().flatten());
            let most = most.map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(most <= 2, "{most} at {step}");
        }
        assert_ne!(paint(&look(0.0, false)), paint(&look(1.0, false)));
    }

    #[test]
    fn text_is_readable_on_it() {
        let dark = paint(&look(0.4, false));
        assert!(dark.iter().flatten().all(|part| *part <= 153));
        let light = paint(&look(0.4, true));
        assert!(light.iter().flatten().all(|part| *part >= 178));
    }

    #[test]
    fn makes_one_picture_for_each_look() {
        let (send, looks) = sync_channel(4);
        send.send(look(0.0, false)).unwrap();
        let empty = Pixels::new(0, 0);
        let size = (30, 90);
        let other = look(0.0, false);
        send.send(Look {
            size,
            ..other.clone()
        })
        .unwrap();
        send.send(Look {
            colors: empty,
            ..other
        })
        .unwrap();
        drop(send);
        let sizes = RefCell::new(Vec::new());
        let show = |pixels: Pixels| sizes.borrow_mut().push((pixels.width(), pixels.height()));
        run(&looks, show, || unreachable!());
        assert_eq!(sizes.into_inner(), [(640, 360), (30, 90), (640, 360)]);
    }
}
