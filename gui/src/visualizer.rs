//! Shows what the music looks like behind the big player. The pictures are made
//! by a thread of their own, one for each time the page asks.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer};
use spotiplayer_core::settings::VisualStyle;

use crate::screen::Screen;
use crate::visuals::{Sound, Visuals};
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
    style: VisualStyle,
    next: bool,
    /// As large as the screen, in pixels, with all that is laid over it.
    screen: Option<(u32, u32)>,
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
    let draw = move || run(&looks, |pixels, whole| show(&shared, pixels, whole));
    let thread = std::thread::Builder::new().name("visualizer".into());
    match thread.spawn(draw) {
        Ok(_) => Some(send),
        Err(e) => {
            log::warn!("cannot show the visualizer: {e}");
            None
        }
    }
}

fn show(shared: &Handle, pixels: SharedPixelBuffer<Rgb8Pixel>, whole: bool) {
    shared.run(move |app| {
        let shown = app.global::<crate::Visualizer>();
        if shown.get_on() {
            shown.set_whole(whole);
            shown.set_picture(Image::from_rgb8(pixels));
            if !shown.get_ready() {
                shown.set_ready(true);
                // Only now, or the cover would come back in between.
                canvas::hide(app);
            }
        }
    });
}

fn run(looks: &Receiver<Look>, show: impl Fn(SharedPixelBuffer<Rgb8Pixel>, bool)) {
    let mut screen = None;
    let mut last = Instant::now();
    let mut now: Option<(Visuals, f32, (usize, [u8; 3]))> = None;
    while let Ok(look) = looks.recv_timeout(IDLE) {
        // Another window, so all is new.
        let same = |(_, tall, _): &(Visuals, f32, _)| (tall - look.tall).abs() < 0.08;
        let (visuals, _, song) = match now.take().filter(same) {
            Some(same) => now.insert(same),
            None => {
                let visuals = Visuals::new(look.style, look.tall, look.song.0, look.song.1);
                now.insert((visuals, look.tall, look.song))
            }
        };
        if *song != look.song {
            *song = look.song;
            visuals.set_song(look.song.0, look.song.1);
        }
        visuals.set_style(look.style);
        if look.next {
            visuals.next();
        }
        // After a pause it goes on where it was.
        let seconds = last.elapsed().as_secs_f32().min(0.07);
        last = Instant::now();
        visuals.draw(seconds, &look.sound);
        if let Some(size) = look.screen {
            let small: Vec<_> = visuals.pixels().collect();
            let screen = screen.get_or_insert_with(Screen::default);
            show(screen.enlarge(&small, visuals.width(), size), true);
            continue;
        }
        let mut pixels = SharedPixelBuffer::new(visuals.width() as u32, visuals.height() as u32);
        let places = pixels.make_mut_slice().iter_mut();
        for (place, [r, g, b]) in places.zip(visuals.pixels()) {
            *place = Rgb8Pixel::new(r, g, b);
        }
        show(pixels, false);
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
    let size = app.window().size();
    let screen = shown.get_full().then_some((size.width, size.height));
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
            style: c.settings.borrow().visual_style,
            next: state.next,
            screen,
        };
        match thread.try_send(look) {
            Ok(()) => (state.next, state.levels) = (false, [0.0; 3]),
            Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => state.thread = None,
        }
    });
}

/// After the settings were read or changed.
pub fn pass(app: &App, on: bool, style: VisualStyle) {
    let shown = app.global::<crate::Visualizer>();
    shown.set_style(style as i32);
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
    let c = controller.clone();
    shown.on_set_style(move |style| {
        let style = match style {
            1 => VisualStyle::Milkdrop,
            _ => VisualStyle::Modern,
        };
        c.change_settings(|settings| settings.visual_style = style);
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
        for tall in [2.0, 2.0, 1.0, 0.5] {
            let look = Look {
                sound: Sound::default(),
                tall,
                song: (tall as usize, [200, 30, 30]),
                style: VisualStyle::Milkdrop,
                next: tall < 2.0,
                screen: (tall < 1.0).then_some((800, 400)),
            };
            send.send(look).unwrap();
        }
        drop(send);
        let heights = RefCell::new(Vec::new());
        run(&looks, |pixels, whole| {
            heights.borrow_mut().push((pixels.height(), whole))
        });
        assert_eq!(
            heights.into_inner(),
            [(540, false), (540, false), (270, false), (400, true)]
        );
    }
}
