//! Shows what the music looks like behind the big player. The pictures are made
//! by a thread of their own, one for each time the page asks.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer};

use crate::visuals::{Sound, Visuals, WIDTH};
use crate::worker::Handle;
use crate::{canvas, playback, scenes, studio, App, Controller, Playback};

/// The thread ends if nobody asked for that long.
const IDLE: Duration = Duration::from_secs(60);

/// What the next picture is made from.
struct Look {
    sound: Sound,
    /// The height as a multiple of the width.
    tall: f32,
    song: (usize, [u8; 3]),
    next: bool,
}

#[derive(Default)]
struct State {
    thread: Option<SyncSender<Look>>,
    /// The user wants another effect.
    next: bool,
    /// The loudest since the last picture.
    levels: [f32; 3],
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn start(shared: Handle) -> Option<SyncSender<Look>> {
    // Whoever is late leaves some out instead of falling behind.
    let (send, looks) = sync_channel(1);
    let draw = move || run(&looks, |pixels| show(&shared, pixels));
    let thread = std::thread::Builder::new().name("visualizer".into());
    match thread.spawn(draw) {
        Ok(_) => Some(send),
        Err(e) => {
            log::warn!("cannot show the visualizer: {e}");
            None
        }
    }
}

fn show(shared: &Handle, pixels: SharedPixelBuffer<Rgb8Pixel>) {
    shared.run(move |app| {
        let shown = app.global::<crate::Visualizer>();
        if shown.get_on() {
            shown.set_picture(Image::from_rgb8(pixels));
            if !shown.get_ready() {
                shown.set_ready(true);
                // Only now, or the cover would come back in between.
                canvas::hide(app);
            }
        }
    });
}

fn run(looks: &Receiver<Look>, show: impl Fn(SharedPixelBuffer<Rgb8Pixel>)) {
    let mut last = Instant::now();
    let mut now: Option<(Visuals, f32, (usize, [u8; 3]))> = None;
    while let Ok(look) = looks.recv_timeout(IDLE) {
        // Another window, so all is new.
        let same = |(_, tall, _): &(Visuals, f32, _)| (tall - look.tall).abs() < 0.08;
        let (visuals, _, song) = match now.take().filter(same) {
            Some(same) => now.insert(same),
            None => {
                let visuals = Visuals::new(look.tall, look.song.0, look.song.1);
                now.insert((visuals, look.tall, look.song))
            }
        };
        if *song != look.song {
            *song = look.song;
            visuals.set_song(look.song.0, look.song.1);
        }
        if look.next {
            visuals.next();
        }
        // After a pause it goes on where it was.
        let seconds = last.elapsed().as_secs_f32().min(0.07);
        last = Instant::now();
        visuals.draw(seconds, &look.sound);
        let mut pixels = SharedPixelBuffer::new(WIDTH as u32, visuals.height() as u32);
        let places = pixels.make_mut_slice().iter_mut();
        for (place, [r, g, b]) in places.zip(visuals.pixels()) {
            *place = Rgb8Pixel::new(r, g, b);
        }
        show(pixels);
    }
}

/// Asks for a picture of what is heard now.
fn tick(c: &Rc<Controller>, app: &App) {
    if !studio::seen(app) {
        return;
    }
    let shown = app.global::<crate::Visualizer>();
    let player = app.global::<Playback>();
    let mut sound = Sound::default();
    // Without a sound here, as when another device plays, it moves calmly.
    let heard = playback::watch(|watch| (watch.levels(), watch.wave()));
    if let Some((levels, wave)) = heard {
        let levels = levels.unwrap_or_default();
        sound.levels = [levels.bass, levels.middle, levels.treble];
        sound.wave = wave;
    } else {
        sound.levels = [0.25; 3];
    }
    let tint = player.get_tint();
    let mut hash = DefaultHasher::new();
    player.get_uri().hash(&mut hash);
    let song = (
        hash.finish() as u32 as usize,
        [tint.red(), tint.green(), tint.blue()],
    );
    STATE.with_borrow_mut(|state| {
        for (most, level) in state.levels.iter_mut().zip(sound.levels) {
            *most = most.max(level);
        }
        sound.levels = state.levels;
        if state.thread.is_none() {
            state.thread = start(c.worker.handle());
        }
        let Some(thread) = &state.thread else { return };
        let look = Look {
            sound,
            tall: shown.get_tall(),
            song,
            next: state.next,
        };
        match thread.try_send(look) {
            Ok(()) => (state.next, state.levels) = (false, [0.0; 3]),
            Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => state.thread = None,
        }
    });
}

/// After the settings were read or changed.
pub fn pass(app: &App, on: bool) {
    let shown = app.global::<crate::Visualizer>();
    if shown.get_on() == on {
        return;
    }
    shown.set_on(on);
    if on {
        shown.set_grain(scenes::grain());
    } else {
        STATE.set(State::default());
        shown.set_ready(false);
        // It is still seen while the cover comes back.
        let weak = app.as_weak();
        slint::Timer::single_shot(Duration::from_secs(1), move || {
            let app = weak.upgrade();
            let shown = app.as_ref().map(|app| app.global::<crate::Visualizer>());
            if let Some(shown) = shown.filter(|shown| !shown.get_on()) {
                shown.set_picture(Image::default());
            }
        });
    }
}

pub fn toggle(c: &Rc<Controller>, app: &App) {
    c.change_settings(|settings| settings.visualizer = !settings.visualizer);
    if !app.global::<crate::Visualizer>().get_on() {
        canvas::show(c, app, app.global::<Playback>().get_uri().as_str());
    }
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let shown = app.global::<crate::Visualizer>();
    let (c, weak) = (controller.clone(), app.as_weak());
    shown.on_toggle(move || {
        if let Some(app) = weak.upgrade() {
            toggle(&c, &app);
        }
    });
    let (c, weak) = (controller.clone(), app.as_weak());
    shown.on_tick(move || {
        if let Some(app) = weak.upgrade() {
            tick(&c, &app);
        }
    });
    shown.on_next(|| STATE.with_borrow_mut(|state| state.next = true));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_one_picture_for_each_look() {
        let (send, looks) = sync_channel(8);
        for tall in [2.0, 2.0, 1.0] {
            let look = Look {
                sound: Sound::default(),
                tall,
                song: (tall as usize, [200, 30, 30]),
                next: tall < 2.0,
            };
            send.send(look).unwrap();
        }
        drop(send);
        let heights = RefCell::new(Vec::new());
        run(&looks, |pixels| heights.borrow_mut().push(pixels.height()));
        assert_eq!(heights.into_inner(), [540, 540, 270]);
    }
}
