//! The sound studio: tempo, pitch, echo and sound around the head, and what
//! moves and vibrates with the music. UI thread only.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::f32::consts::{PI, TAU};
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Timer, TimerMode};
use spotiplayer_core::studio::{Space, Studio, Way, MOST_PITCH, MOST_TURNS, POINTS, TEMPOS};

use crate::scenes::Dust;
use crate::{platform, playback, App, Controller, Playback};

/// Moves within this time tell how fast it was thrown.
const THROW: Duration = Duration::from_millis(120);
/// No own path takes longer.
const LONGEST: Duration = Duration::from_secs(20);

#[derive(Default)]
struct State {
    /// Where the finger was, and when.
    trail: VecDeque<(Instant, f32, f32)>,
    /// To not write for every move of a slider.
    saving: Timer,
    checked: Option<Instant>,
    /// When the lights moved last.
    looked: Option<Instant>,
    /// Only while the studio is open.
    dust: Option<(Dust, Instant)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// What the presets change; the rest stays as the user likes it.
fn preset(index: i32, studio: &mut Studio) {
    let (tempo, reverb) = match index {
        1 => (0.84, 0.45),
        2 => (1.25, 0.0),
        3 => (1.0, 0.6),
        _ => (1.0, 0.0),
    };
    (studio.tempo, studio.linked, studio.reverb) = (tempo, true, reverb);
}

fn preset_of(studio: &Studio) -> i32 {
    let same = |index: &i32| {
        let mut other = studio.clone();
        preset(*index, &mut other);
        let sound = |s: &Studio| (s.tempo, s.factor(), s.reverb);
        sound(&other) == sound(studio)
    };
    (0..4).find(same).unwrap_or(-1)
}

fn show(app: &App, studio: &Studio) {
    let shown = app.global::<crate::Studio>();
    shown.set_changed_sound(preset_of(studio) != 0);
    shown.set_tempo(studio.tempo);
    shown.set_pitch(12.0 * studio.factor().log2());
    shown.set_linked(studio.linked);
    shown.set_reverb(studio.reverb);
    shown.set_preset(preset_of(studio));
    let space = &studio.space;
    shown.set_space(space.on);
    let way = Way::ALL.iter().position(|way| *way == space.way);
    shown.set_way(way.unwrap_or(0) as i32);
    shown.set_turns(space.turns);
    shown.set_width(space.width);
    shown.set_moves(studio.moves);
    shown.set_beats(studio.beats);
}

/// Changes the sound at once, and the settings a little later.
fn change(c: &Rc<Controller>, change: impl FnOnce(&mut Studio)) {
    let Some(app) = c.app.upgrade() else { return };
    let studio = {
        let mut settings = c.settings.borrow_mut();
        let before = settings.studio.clone();
        change(&mut settings.studio);
        settings.studio = std::mem::take(&mut settings.studio).sane();
        if settings.studio == before {
            return;
        }
        settings.studio.clone()
    };
    show(&app, &studio);
    playback::set_studio(studio);
    let c = c.clone();
    STATE.with_borrow(|state| {
        let later = Duration::from_millis(600);
        state.saving.start(TimerMode::SingleShot, later, move || {
            c.change_settings(|settings| settings.studio.space.held = false);
        });
    });
}

/// For the desk of a DJ.
pub fn turn(c: &Rc<Controller>, tempo: Option<f32>, reverb: Option<f32>) {
    change(c, |studio| {
        if let Some(tempo) = tempo {
            studio.tempo = tempo;
        }
        studio.reverb = reverb.unwrap_or(studio.reverb);
    });
}

/// After the settings were read or restored.
pub fn pass(app: &App, studio: &Studio) {
    let studio = studio.clone().sane();
    show(app, &studio);
    playback::set_studio(studio);
}

/// In rounds per minute around the head, if the finger was still moving.
fn thrown(trail: &VecDeque<(Instant, f32, f32)>) -> Option<f32> {
    let (last, x, y) = *trail.back()?;
    let recent = |(at, ..): &&(Instant, f32, f32)| last - *at <= THROW;
    let (first, from_x, from_y) = *trail.iter().find(recent)?;
    let seconds = (last - first).as_secs_f32();
    if seconds < 0.03 || x.hypot(y) < 0.15 || from_x.hypot(from_y) < 0.15 {
        return None;
    }
    let angle = |x: f32, y: f32| x.atan2(-y);
    let way = (angle(x, y) - angle(from_x, from_y) + PI).rem_euclid(TAU) - PI;
    let turns = way / TAU / seconds * 60.0;
    // Putting it down is not throwing it. A real throw would be dizzying.
    (turns.abs() > 12.0).then(|| (turns * 0.35).clamp(-MOST_TURNS, MOST_TURNS))
}

/// Points at even times, so the sound moves as the finger did.
fn drawn(trail: &VecDeque<(Instant, f32, f32)>) -> Option<Vec<[f32; 2]>> {
    let (start, end) = (trail.front()?.0, trail.back()?.0);
    let count = ((end - start).as_secs_f32() * POINTS as f32) as usize;
    let far = |place: &(Instant, f32, f32)| (place.1 - trail[0].1).hypot(place.2 - trail[0].2);
    // A tap is no path.
    if count < 6 || trail.iter().map(far).fold(0.0, f32::max) < 0.15 {
        return None;
    }
    let mut points = Vec::with_capacity(count);
    let mut after = 1;
    for n in 0..count {
        let time = start + Duration::from_secs_f32(n as f32 / POINTS as f32);
        while after + 1 < trail.len() && trail[after].0 < time {
            after += 1;
        }
        let (one, two) = (trail[after - 1], trail[after]);
        let length = (two.0 - one.0).as_secs_f32().max(1e-4);
        let part = (time.saturating_duration_since(one.0).as_secs_f32() / length).min(1.0);
        let mix = |a: f32, b: f32| a + (b - a) * part;
        points.push([mix(one.1, two.1), mix(one.2, two.2)]);
    }
    Some(points)
}

fn hold(c: &Rc<Controller>, x: f32, y: f32) {
    // Not further away than the edge.
    let far = x.hypot(y).max(1.0);
    let (x, y) = (x / far, y / far);
    STATE.with_borrow_mut(|state| {
        let now = Instant::now();
        state.trail.push_back((now, x, y));
        while state
            .trail
            .front()
            .is_some_and(|(at, ..)| now - *at > LONGEST)
        {
            state.trail.pop_front();
        }
    });
    change(c, |studio| {
        (studio.space.x, studio.space.y, studio.space.held) = (x, y, true);
        // Whoever takes it wants to hear it.
        studio.space.on = true;
    });
}

fn release(c: &Rc<Controller>) {
    let mut trail = STATE.with_borrow_mut(|state| std::mem::take(&mut state.trail));
    let Some((_, x, y)) = trail.back().copied() else {
        return;
    };
    // A finger that waits does not move, so it says nothing.
    trail.push_back((Instant::now(), x, y));
    change(c, |studio| {
        let space = &mut studio.space;
        space.held = false;
        match space.way {
            Way::Drawn => {
                if let Some(points) = drawn(&trail) {
                    space.drawn = points;
                    space.turns = Space::default().turns;
                }
            }
            Way::Still => {}
            _ => {
                if let Some(turns) = thrown(&trail) {
                    space.turns = turns;
                }
            }
        }
    });
}

/// Whether anybody sees the app. Asks only once a second, as that costs a bit.
pub fn seen(app: &App) -> bool {
    let due = STATE.with_borrow_mut(|state| {
        let due = state
            .checked
            .is_none_or(|at| at.elapsed() > Duration::from_secs(1));
        if due {
            state.checked = Some(Instant::now());
        }
        due
    });
    if !due {
        return true;
    }
    let seen = platform::may_animate();
    app.global::<crate::Studio>().set_asleep(!seen);
    seen
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let studio = app.global::<crate::Studio>();
    macro_rules! on {
        ($setter:ident, |$s:ident $(, $arg:ident)*| $body:expr) => {{
            let c = controller.clone();
            studio.$setter(move |$($arg),*| change(&c, |$s| $body));
        }};
    }
    on!(on_choose, |s, index| preset(index, s));
    // In whole percents, and the middle is easy to hit.
    on!(on_set_tempo, |s, tempo| {
        let tempo = (tempo.clamp(TEMPOS.0, TEMPOS.1) * 100.0).round() / 100.0;
        s.tempo = if (tempo - 1.0).abs() < 0.02 {
            1.0
        } else {
            tempo
        };
    });
    on!(on_set_pitch, |s, pitch| {
        s.linked = false;
        s.pitch = (pitch.clamp(-MOST_PITCH, MOST_PITCH) * 2.0).round() / 2.0;
    });
    on!(on_toggle_linked, |s| {
        // The sound stays as it is when it is taken apart.
        s.pitch = (Studio::pitch_of(s.tempo) * 2.0).round() / 2.0;
        s.linked = !s.linked;
    });
    on!(on_set_reverb, |s, reverb| s.reverb =
        (reverb * 100.0).round() / 100.0);
    on!(on_toggle_space, |s| s.space.on = !s.space.on);
    on!(
        on_set_way,
        |s, way| if let Some(way) = Way::ALL.get(way as usize) {
            s.space.way = *way;
        }
    );
    on!(on_set_turns, |s, turns| s.space.turns = turns.round());
    on!(on_set_width, |s, width| s.space.width = width);
    on!(on_toggle_moves, |s| s.moves = !s.moves);
    on!(on_toggle_beats, |s| s.beats = !s.beats);
    let c = controller.clone();
    studio.on_hold(move |x, y| hold(&c, x, y));
    let c = controller.clone();
    studio.on_release(move || release(&c));

    let weak = app.as_weak();
    studio.on_look(move || {
        let Some(app) = weak.upgrade().filter(seen) else {
            return;
        };
        let shown = app.global::<crate::Studio>();
        let Some((levels, (x, y))) = playback::watch(|watch| (watch.levels(), watch.place()))
        else {
            return;
        };
        let levels = levels.unwrap_or_default();
        // Up at once, and down softly.
        // It may ask less often than every 16 ms.
        let late = STATE.with_borrow_mut(|state| state.looked.replace(Instant::now()));
        let steps = late.map_or(1.0, |at| at.elapsed().as_secs_f32() / 0.016);
        let steps = steps.clamp(1.0, 5.0);
        let fall = |shown: f32, level: f32| match shown * 0.9_f32.powf(steps) {
            soft if soft > level => (soft * 1000.0).round() / 1000.0,
            _ => level,
        };
        shown.set_bass(fall(shown.get_bass(), levels.bass));
        shown.set_middle(fall(shown.get_middle(), levels.middle));
        shown.set_treble(fall(shown.get_treble(), levels.treble));
        let loud = (levels.bass + levels.middle) / 2.0;
        shown.set_swell(shown.get_swell() + (loud - shown.get_swell()) * 0.02 * steps);
        let way = (0.004 + 0.008 * shown.get_swell()) * steps;
        shown.set_drift((shown.get_drift() + way) % (TAU * 10.0));
        // Under a finger it is there at once, and in silence it stays.
        let held = STATE.with_borrow(|state| state.trail.back().map(|(_, x, y)| (*x, *y)));
        let playing = app.global::<Playback>().get_playing();
        let place = held.or(playing.then_some((x, y)));
        let place = place.unwrap_or((shown.get_x(), shown.get_y()));
        shown.set_x(place.0);
        shown.set_y(place.1);
        if !shown.get_around() {
            STATE.with_borrow_mut(|state| state.dust = None);
            return;
        }
        let levels = [shown.get_bass(), shown.get_middle(), shown.get_treble()];
        let width = shown.get_width();
        let color = shown.get_color();
        shown.set_dust(STATE.with_borrow_mut(|state| {
            let start = || (Dust::new(), Instant::now());
            let (dust, last) = state.dust.get_or_insert_with(start);
            let seconds = last.elapsed().as_secs_f32().min(0.1);
            *last = Instant::now();
            dust.draw(seconds, place, width, levels, color)
        }));
    });
    let weak = app.as_weak();
    studio.on_feel(move || {
        let Some(app) = weak.upgrade().filter(seen) else {
            return;
        };
        let _ = &app;
        if let Some(strength) = playback::watch(spotiplayer_player::Watch::beat).flatten() {
            platform::beat(strength);
        }
    });
    let weak = app.as_weak();
    studio.on_wake(move || {
        if let Some(app) = weak.upgrade() {
            seen(&app);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trail(places: impl Iterator<Item = (f32, f32)>) -> VecDeque<(Instant, f32, f32)> {
        let start = Instant::now();
        let at = |n: usize| start + Duration::from_millis(16 * n as u64);
        places
            .enumerate()
            .map(|(n, (x, y))| (at(n), x, y))
            .collect()
    }

    #[test]
    fn knows_its_presets() {
        for index in 0..4 {
            let mut studio = Studio::default();
            preset(index, &mut studio);
            assert_eq!(preset_of(&studio), index);
            assert_eq!(studio.is_on(), index > 0);
        }
        let other = Studio {
            tempo: 0.9,
            ..Default::default()
        };
        assert_eq!(preset_of(&other), -1);
    }

    #[test]
    fn spins_when_thrown() {
        let around = |step: f32| {
            trail(
                (0..20)
                    .map(move |n| (n as f32 * step).sin_cos())
                    .map(|(s, c)| (s, -c)),
            )
        };
        let right = thrown(&around(0.1)).unwrap();
        assert!(right > 12.0, "{right}");
        assert!(thrown(&around(-0.1)).unwrap() < -12.0);
        assert_eq!(thrown(&around(0.001)), None);
        assert_eq!(thrown(&trail(std::iter::empty())), None);
    }

    #[test]
    fn keeps_a_path_but_not_a_tap() {
        let path = drawn(&trail((0..126).map(|n| (n as f32 / 125.0, 0.5)))).unwrap();
        assert_eq!(path.len(), 2 * POINTS);
        assert!((path[POINTS][0] - 0.5).abs() < 0.02, "{:?}", path[POINTS]);
        assert!(drawn(&trail((0..60).map(|_| (0.1, 0.1)))).is_none());
        assert!(drawn(&trail(std::iter::once((0.0, 0.0)))).is_none());
    }
}
