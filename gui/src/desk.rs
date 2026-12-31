//! The desk of a DJ: works the sound here, or that of another device of the
//! user. UI thread only.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use spotiplayer_core::cloud::Computer;
use spotiplayer_core::desk::{Desk, Pad, BEATS, MOST, PADS};
use spotiplayer_core::remote::{Event, Link, Order, Shown};
use spotiplayer_core::studio::TEMPOS;
use spotiplayer_core::vault::Secret;
use spotiplayer_player::Command;

use crate::account::{load, save};
use crate::cloud::orders;
use crate::{demo, platform, playback, studio, tempo, App, Controller, Playback};

/// A shorter touch leaves the effect on.
const TAP: Duration = Duration::from_millis(250);
/// The other side needs a moment to say the same.
const OWN: Duration = Duration::from_millis(600);
/// How often to look for something new.
const LOOK: Duration = Duration::from_millis(100);
/// The middle of the filter is easy to hit.
const MIDDLE: f32 = 0.06;
const SLOWED: (f32, f32) = (0.84, 0.45);
/// How long a record that was thrown back turns.
const SPIN: Duration = Duration::from_millis(900);
/// The marks in songs.
const CUES: &str = "cues.json";
/// The keys of paired devices.
const PARTNERS: &str = "partners.json";

type Cues = BTreeMap<String, [Option<u32>; 4]>;

#[derive(Default)]
struct State {
    desk: Desk,
    tempo: f32,
    reverb: f32,
    /// When this side changed something last.
    changed: Option<Instant>,
    /// When a pad was touched, if that turned it on.
    touched: Option<Instant>,
    /// To the other devices of the user, while there is something to say.
    link: Option<Link>,
    hosting: bool,
    /// Somebody works this device from another one.
    guest: bool,
    cues: Option<Cues>,
    /// The address of the cover that is shown.
    cover: String,
    /// The device whose sound is worked, or none for this one.
    target: Option<String>,
    shown: Shown,
    tilting: bool,
    looking: Timer,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State { tempo: 1.0, ..Default::default() });
    static LEVEL: Cell<f32> = const { Cell::new(0.0) };
}

fn with<T>(act: impl FnOnce(&mut State) -> T) -> T {
    STATE.with_borrow_mut(act)
}

pub fn own_name() -> String {
    let name = platform::device_name().filter(|name| !name.trim().is_empty());
    name.unwrap_or_else(|| "Computer".into())
}

/// Works this app itself, so that everything can be tried.
pub fn demo_computer() -> Computer {
    Computer {
        id: "demo".into(),
        name: "Living room PC".into(),
    }
}

/// Connects this device with the others, if it is not yet.
fn link() -> bool {
    if with(|state| state.link.is_some()) {
        return true;
    }
    // Comes from another thread.
    let event = Arc::new(|event| {
        let _ = slint::invoke_from_event_loop(move || {
            playback::with_controller(|c| {
                if let Some(app) = c.app.upgrade() {
                    happened(c, &app, event);
                }
            });
        });
    });
    let path = platform::settings_path().with_file_name(PARTNERS);
    let link = if demo::active() {
        let link = Link::alone("demo", &own_name(), path, event);
        link.host(true);
        link
    } else {
        let Some((device, find)) = orders::way() else {
            return false;
        };
        Link::new(find, &device, &own_name(), path, event)
    };
    with(|state| state.link = Some(link));
    true
}

/// Ends the connection if nobody needs it.
fn unlink() {
    let old = with(|state| {
        let needed = state.hosting || state.target.is_some() || demo::active();
        if needed {
            None
        } else {
            state.link.take()
        }
    });
    drop(old);
}

/// Lets others work this device, or no longer.
pub fn host(on: bool) {
    if with(|state| state.hosting) == on || (on && !link()) {
        return;
    }
    with(|state| {
        state.hosting = on;
        if let Some(link) = &state.link {
            link.host(on);
        }
    });
    unlink();
}

/// All other devices have to be paired again.
pub fn forget_partners() {
    match with(|state| state.link.as_ref().map(Link::forget)) {
        Some(()) => {}
        None => {
            let path = platform::settings_path().with_file_name(PARTNERS);
            if let Err(e) = Secret::new(path).remove() {
                log::warn!("cannot forget the paired devices: {e}");
            }
        }
    }
}

/// Before signing out.
pub fn leave_account() {
    forget_partners();
    let old = with(|state| {
        (state.hosting, state.target) = (false, None);
        state.link.take()
    });
    drop(old);
}

fn has_guests() -> bool {
    with(|state| state.guest)
}

/// Something that another device did.
fn happened(c: &Rc<Controller>, app: &App, event: Event) {
    let ui = app.global::<crate::Desk>();
    match event {
        Event::Came(name) => {
            with(|state| state.guest = true);
            app.set_notice(format!("{name} is at the desk").into());
            pass(with(|state| state.desk));
            look_often(app);
        }
        Event::Order(order) => apply(c, app, order),
        Event::Empty => {
            with(|state| state.guest = false);
            if !ui.get_open() || with(|state| state.target.is_some()) {
                reset();
            }
        }
        Event::Code { name, code } => {
            ui.set_guest(name.into());
            ui.set_own_code(format!("{} {}", &code[..3], &code[3..]).into());
        }
        Event::CodeOver => ui.set_own_code(SharedString::default()),
        _ if with(|state| state.target.is_none()) => {}
        Event::Shown(shown) => {
            ui.set_connecting(false);
            ui.set_asks_code(false);
            with(|state| state.shown = *shown);
            show(app);
        }
        Event::NeedsCode => {
            ui.set_connecting(false);
            ui.set_asks_code(true);
        }
        Event::WrongCode => {
            ui.set_connecting(false);
            ui.set_asks_code(true);
            ui.set_wrong_code(true);
        }
        Event::Left => {
            let known = with(|state| state.shown.tempo > 0.0);
            let problem = match (known, ui.get_asks_code()) {
                (true, _) => "The connection was lost",
                (_, true) => "Try again in a few minutes",
                _ => "The computer is not reachable",
            };
            leave_target(app);
            ui.set_problem(problem.into());
            pass(Desk::default());
            show_targets(app);
            show(app);
        }
    }
}

/// Nobody is at the desk any more, so it must not keep changing the sound.
fn reset() {
    with(|state| state.desk = Desk::default());
    playback::set_desk(Desk::default());
}

/// Changes the sound here.
fn pass(desk: Desk) {
    let mut desk = desk.sane();
    desk.armed = true;
    with(|state| state.desk = desk);
    playback::set_desk(desk);
}

fn apply(c: &Rc<Controller>, app: &App, order: Order) {
    match order {
        Order::Desk(desk) => pass(Desk {
            bpm: with(|state| state.desk.bpm),
            ..desk
        }),
        Order::Tempo(tempo) => studio::turn(c, Some(tempo), None),
        Order::Reverb(reverb) => studio::turn(c, None, Some(reverb)),
        Order::Toggle => app.global::<Playback>().invoke_toggle(),
        Order::Next => playback::send(Command::Next),
        Order::Previous => playback::send(Command::Previous),
        Order::Out => echo_out(),
        Order::Cue(index) => cue(app, index, false),
        Order::Forget(index) => cue(app, index, true),
        Order::Jump(beats) => jump(app, beats),
    }
}

fn cues<T>(act: impl FnOnce(&mut Cues) -> T) -> T {
    with(|state| act(state.cues.get_or_insert_with(|| load(CUES))))
}

/// Sets a mark in the song, goes there or takes it away.
fn cue(app: &App, index: u8, forget: bool) {
    let uri = app.global::<Playback>().get_uri().to_string();
    let index = usize::from(index);
    if uri.is_empty() || index >= 4 {
        return;
    }
    let place = cues(|cues| cues.get(&uri).and_then(|marks| marks[index]));
    if let (Some(place), false) = (place, forget) {
        return playback::send(Command::Seek(place));
    }
    cues(|cues| {
        let marks = cues.entry(uri.clone()).or_default();
        marks[index] = (!forget).then(playback::position_ms);
        if marks.iter().all(Option::is_none) {
            cues.remove(&uri);
        }
        save(CUES, cues);
    });
}

/// So many beats on or back.
fn jump(app: &App, beats: i8) {
    let bpm = tempo::bpm_of(&app.global::<Playback>().get_uri());
    let song = Desk {
        bpm,
        ..Default::default()
    };
    let by = (f32::from(beats) * song.beat() * 1000.0) as i32;
    let place = playback::position_ms().saturating_add_signed(by);
    playback::send(Command::Seek(place));
}

/// The next song begins while the echo of this one still rings.
fn echo_out() {
    let desk = with(|state| state.desk);
    let echo = |mut desk: Desk, on| {
        desk.pads[Pad::Echo as usize] = on;
        desk
    };
    pass(echo(desk, true));
    let beats = Duration::from_secs_f32(desk.beat() * 2.0);
    Timer::single_shot(beats, move || {
        playback::send(Command::Next);
        let desk = with(|state| state.desk);
        // What still comes of the old song is not to go into the echo.
        let clean = Desk::default();
        let clean = Desk {
            filter: clean.filter,
            parts: clean.parts,
            ..desk
        };
        pass(echo(clean, false));
    });
}

/// To the device that is worked.
fn order(c: &Rc<Controller>, app: &App, order: Order) {
    let sent = with(|state| {
        state.changed = Some(Instant::now());
        match &order {
            Order::Desk(desk) => state.desk = *desk,
            Order::Tempo(tempo) => state.tempo = *tempo,
            Order::Reverb(reverb) => state.reverb = *reverb,
            _ => {}
        }
        let link = state.link.as_ref().filter(|_| state.target.is_some());
        link.map(|link| link.send(order.clone())).is_some()
    });
    if !sent {
        apply(c, app, order);
    }
    show(app);
}

fn change(c: &Rc<Controller>, app: &App, change: impl FnOnce(&mut Desk)) {
    let mut desk = with(|state| state.desk);
    change(&mut desk);
    if desk != with(|state| state.desk) {
        order(c, app, Order::Desk(desk));
    }
}

/// What plays here.
fn own(app: &App) -> Shown {
    let playing = app.global::<Playback>();
    let sound = app.global::<crate::Studio>();
    Shown {
        title: playing.get_title().into(),
        artist: playing.get_artist().into(),
        cover: playback::cover_url(),
        playing: playing.get_playing(),
        desk: with(|state| state.desk),
        tempo: sound.get_tempo(),
        reverb: sound.get_reverb(),
        cues: cues(|cues| {
            let marks = cues.get(playing.get_uri().as_str()).copied();
            marks.unwrap_or_default().map(|mark| mark.is_some())
        }),
    }
}

fn show_cover(app: &App, url: &str) {
    if with(|state| state.cover == url) {
        return;
    }
    with(|state| state.cover = url.into());
    app.global::<crate::Desk>().set_cover(Image::default());
    // Another device must not send this one anywhere else.
    if !url.starts_with("https://i.scdn.co/") && !demo::active() {
        return;
    }
    let wanted = url.to_string();
    playback::with_controller(|c| {
        c.worker.load_cover(wanted.clone(), move |app, cover| {
            if with(|state| state.cover == wanted) {
                app.global::<crate::Desk>().set_cover(cover);
            }
        });
    });
}

fn flags(now: &ModelRc<bool>, wanted: &[bool]) -> Option<ModelRc<bool>> {
    let same = now.iter().eq(wanted.iter().copied());
    (!same).then(|| ModelRc::new(VecModel::from(wanted.to_vec())))
}

fn show(app: &App) {
    let ui = app.global::<crate::Desk>();
    if !ui.get_open() {
        return;
    }
    let mine = own(app);
    let (shown, desk, tempo, reverb) = with(|state| {
        let shown = match state.target {
            Some(_) => state.shown.clone(),
            None => mine,
        };
        if state.changed.is_none_or(|at| at.elapsed() > OWN) {
            state.desk = shown.desk;
            (state.tempo, state.reverb) = (shown.tempo, shown.reverb);
        }
        (shown, state.desk, state.tempo, state.reverb)
    });
    show_cover(app, &shown.cover);
    ui.set_title(shown.title.into());
    ui.set_artist(shown.artist.into());
    ui.set_playing(shown.playing);
    ui.set_filter(desk.filter);
    let [bass, middle, treble] = desk.parts.map(|part| part / MOST);
    ui.set_bass(bass);
    ui.set_middle(middle);
    ui.set_treble(treble);
    ui.set_sharp(desk.sharp);
    if let Some(pads) = flags(&ui.get_pads(), &desk.pads) {
        ui.set_pads(pads);
    }
    if let Some(cues) = flags(&ui.get_cues(), &shown.cues) {
        ui.set_cues(cues);
    }
    let beats = BEATS.iter().position(|beats| *beats == desk.beats);
    ui.set_beats(beats.map_or(-1, |index| index as i32));
    ui.set_tempo(tempo);
    ui.set_reverb(reverb);
    ui.set_slowed((tempo - SLOWED.0).abs() < 0.005 && (reverb - SLOWED.1).abs() < 0.005);
}

/// The devices to choose from.
pub fn show_targets(app: &App) {
    let ui = app.global::<crate::Desk>();
    let computers = orders::computers();
    let chosen = with(|state| state.target.clone());
    let names = std::iter::once("This device".into())
        .chain(computers.iter().map(|c| SharedString::from(&c.name)));
    ui.set_targets(ModelRc::new(VecModel::from_iter(names)));
    let index = computers
        .iter()
        .position(|c| Some(&c.id) == chosen.as_ref());
    ui.set_target(index.map_or(0, |index| index as i32 + 1));
}

fn leave_target(app: &App) {
    with(|state| {
        state.shown = Shown::default();
        state.changed = None;
        state.desk = Desk::default();
        if state.target.take().is_some() {
            if let Some(link) = &state.link {
                link.leave();
            }
        }
    });
    unlink();
    let ui = app.global::<crate::Desk>();
    ui.set_connecting(false);
    ui.set_asks_code(false);
    ui.set_wrong_code(false);
}

fn choose(app: &App, index: i32) {
    let ui = app.global::<crate::Desk>();
    ui.set_problem(SharedString::default());
    leave_target(app);
    if index == 0 {
        pass(Desk::default());
        show_targets(app);
        return show(app);
    }
    let computers = orders::computers();
    let Some(computer) = computers.get(index as usize - 1).cloned() else {
        return;
    };
    // The sound here has its rest.
    playback::set_desk(Desk::default());
    if !link() {
        return;
    }
    with(|state| {
        if let Some(link) = &state.link {
            crate::usage::used("desk_remote");
            link.reach(&computer.id);
        }
        state.target = Some(computer.id);
    });
    ui.set_connecting(true);
    show_targets(app);
    show(app);
}

/// While somebody is at the desk, here or elsewhere.
fn look_often(app: &App) {
    let weak = app.as_weak();
    with(|state| {
        if state.looking.running() {
            return;
        }
        state.looking.start(TimerMode::Repeated, LOOK, move || {
            if let Some(app) = weak.upgrade() {
                look(&app);
            }
        });
    });
}

fn look(app: &App) {
    let open = app.global::<crate::Desk>().get_open();
    let guests = has_guests();
    if !open && !guests {
        return with(|state| state.looking.stop());
    }
    if with(|state| state.target.is_none()) || guests {
        let playing = app.global::<Playback>().get_uri();
        let speed = app.global::<crate::Studio>().get_tempo().max(TEMPOS.0);
        let bpm = tempo::bpm_of(&playing) * speed;
        let mut desk = with(|state| state.desk);
        if desk.bpm != bpm {
            desk.bpm = bpm;
            pass(desk);
        }
    }
    if guests {
        let shown = own(app);
        with(|state| {
            if let Some(link) = &state.link {
                link.show(shown);
            }
        });
    }
    if open {
        show(app);
    }
}

fn open(c: &Rc<Controller>, app: &App) {
    let ui = app.global::<crate::Desk>();
    crate::usage::used("desk");
    ui.set_open(true);
    ui.set_problem(SharedString::default());
    ui.set_can_tilt(cfg!(target_os = "android"));
    orders::look(c);
    show_targets(app);
    pass(with(|state| state.desk));
    look_often(app);
    show(app);
}

fn close(c: &Rc<Controller>, app: &App) {
    set_tilting(c, app, false);
    app.global::<crate::Desk>().set_open(false);
    leave_target(app);
    if !has_guests() {
        reset();
    }
}

/// `tilt` is from -1 for the left to 1 for the right.
fn tilted(level: f32, tilt: f32) -> f32 {
    let wanted = match tilt.abs() < 0.12 {
        true => 0.0,
        false => (tilt.abs() - 0.12) / 0.88 * tilt.signum(),
    };
    let level = level + (wanted.clamp(-1.0, 1.0) - level) * 0.35;
    if level.abs() < 0.01 && wanted == 0.0 {
        0.0
    } else {
        level
    }
}

fn set_tilting(c: &Rc<Controller>, app: &App, on: bool) {
    if with(|state| std::mem::replace(&mut state.tilting, on)) == on {
        return;
    }
    app.global::<crate::Desk>().set_tilting(on);
    platform::set_tilt(on);
    LEVEL.set(0.0);
    change(c, app, |desk| desk.filter = 0.0);
}

/// Turns an effect on or off, as a finger comes or goes.
fn hold(c: &Rc<Controller>, app: &App, pad: i32, down: bool) {
    let pad = pad as usize;
    if pad >= PADS {
        return;
    }
    let mut desk = with(|state| state.desk);
    if pad == Pad::Spin as usize {
        // Turns until it is over, however long the finger is there.
        if !down || desk.pads[pad] {
            return;
        }
        let weak = Rc::downgrade(c);
        Timer::single_shot(SPIN, move || {
            let Some(c) = weak.upgrade() else { return };
            if let Some(app) = c.app.upgrade() {
                change(&c, &app, |desk| desk.pads[pad] = false);
            }
        });
        desk.pads[pad] = true;
        return order(c, app, Order::Desk(desk));
    }
    let on = desk.pads[pad];
    let touched = with(|state| match down {
        true => std::mem::replace(&mut state.touched, (!on).then(Instant::now)),
        false => state.touched.take(),
    });
    desk.pads[pad] = down || touched.is_some_and(|at| at.elapsed() < TAP);
    order(c, app, Order::Desk(desk));
}

/// A hand on the record; `None` takes it off.
fn scratch(c: &Rc<Controller>, app: &App, hand: Option<f32>) {
    change(c, app, |desk| desk.hand = hand);
}

fn connect_pads(app: &App, controller: &Rc<Controller>) {
    let ui = app.global::<crate::Desk>();
    on!(ui.on_hold, controller, |c, app, pad, down| hold(
        &c, &app, pad, down
    ));
    on!(ui.on_scratch, controller, |c, app, place| scratch(
        &c,
        &app,
        Some(place)
    ));
    on!(ui.on_let_go, controller, |c, app| scratch(&c, &app, None));
    on!(ui.on_choose_beats, controller, |c, app, index| {
        if let Some(beats) = BEATS.get(index as usize) {
            change(&c, &app, |desk| desk.beats = *beats);
        }
    });
    on!(ui.on_fire, controller, |c, app, shot| {
        change(&c, &app, |desk| {
            if let Some(shot) = desk.shots.get_mut(shot as usize) {
                *shot = shot.checked_add(1).unwrap_or(1);
            }
        });
    });
    on!(ui.on_cue, controller, |c, app, index| order(
        &c,
        &app,
        Order::Cue(index as u8)
    ));
    on!(ui.on_forget_cue, controller, |c, app, index| order(
        &c,
        &app,
        Order::Forget(index as u8)
    ));
    on!(ui.on_jump, controller, |c, app, beats| order(
        &c,
        &app,
        Order::Jump(beats as i8)
    ));
    on!(ui.on_enter_code, controller, |_c, app, code| {
        let ui = app.global::<crate::Desk>();
        ui.set_wrong_code(false);
        ui.set_connecting(true);
        with(|state| {
            if let Some(link) = &state.link {
                link.pair(&code);
            }
        });
    });
    on!(ui.on_refuse, controller, |_c, _app| {
        with(|state| {
            if let Some(link) = &state.link {
                link.refuse();
            }
        });
    });
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let ui = app.global::<crate::Desk>();
    on!(ui.on_show, controller, |c, app| open(&c, &app));
    on!(ui.on_close, controller, |c, app| close(&c, &app));
    on!(ui.on_choose, controller, |_c, app, index| choose(
        &app, index
    ));
    on!(ui.on_set_filter, controller, |c, app, filter, sharp| {
        set_tilting(&c, &app, false);
        let filter = if filter.abs() < MIDDLE { 0.0 } else { filter };
        change(&c, &app, |desk| (desk.filter, desk.sharp) = (filter, sharp));
    });
    on!(ui.on_set_part, controller, |c, app, part, value| {
        let value = value * MOST;
        let value = if (value - 1.0).abs() < MIDDLE {
            1.0
        } else {
            value
        };
        change(&c, &app, |desk| desk.parts[part as usize] = value);
    });
    on!(ui.on_toggle_part, controller, |c, app, part| {
        change(&c, &app, |desk| {
            let part = &mut desk.parts[part as usize];
            *part = if *part > 0.0 { 0.0 } else { 1.0 };
        });
    });
    connect_pads(app, controller);
    on!(ui.on_set_tempo, controller, |c, app, tempo| {
        let tempo = (tempo.clamp(TEMPOS.0, TEMPOS.1) * 100.0).round() / 100.0;
        let tempo = if (tempo - 1.0).abs() < 0.02 {
            1.0
        } else {
            tempo
        };
        order(&c, &app, Order::Tempo(tempo));
    });
    on!(ui.on_set_reverb, controller, |c, app, reverb| {
        order(&c, &app, Order::Reverb((reverb * 100.0).round() / 100.0));
    });
    on!(ui.on_toggle_slowed, controller, |c, app| {
        let (tempo, reverb) = match app.global::<crate::Desk>().get_slowed() {
            true => (1.0, 0.0),
            false => SLOWED,
        };
        order(&c, &app, Order::Tempo(tempo));
        order(&c, &app, Order::Reverb(reverb));
    });
    on!(ui.on_toggle, controller, |c, app| order(
        &c,
        &app,
        Order::Toggle
    ));
    on!(ui.on_next, controller, |c, app| order(
        &c,
        &app,
        Order::Next
    ));
    on!(ui.on_previous, controller, |c, app| order(
        &c,
        &app,
        Order::Previous
    ));
    on!(ui.on_echo_out, controller, |c, app| order(
        &c,
        &app,
        Order::Out
    ));
    on!(ui.on_toggle_tilt, controller, |c, app| {
        let on = with(|state| !state.tilting);
        set_tilting(&c, &app, on);
    });
    on!(ui.on_feel_tilt, controller, |c, app| {
        let level = tilted(LEVEL.get(), platform::tilt());
        LEVEL.set(level);
        change(&c, &app, |desk| desk.filter = level);
    });
    let downloads = app.global::<crate::DownloadList>();
    on!(downloads.on_look, controller, |c, _app| orders::show_sent(
        &c
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tilting_has_a_middle() {
        let settle = |tilt: f32| (0..60).fold(0.3, |level, _| tilted(level, tilt));
        assert_eq!(settle(0.05), 0.0);
        assert!((settle(1.0) - 1.0).abs() < 0.01);
        assert!((settle(-3.0) + 1.0).abs() < 0.01);
    }
}
