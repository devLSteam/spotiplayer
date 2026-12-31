//! The debug mode: how the app is doing, on top of every page. It never shows
//! anything that lets somebody else in, as people send it to others.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};

use crate::stats::{Meter, Speed};
use crate::{canvas, platform, playback, App, Controller, Debug, DebugFact};

/// A name and what is known about it. Without the latter, it is a title.
pub type Facts = Vec<(&'static str, String)>;

struct State {
    _timer: Timer,
    meter: Meter,
    facts: Rc<VecModel<DebugFact>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn chip(speed: &Speed) -> String {
    let mut parts = Vec::new();
    if let Some((fps, longest)) = speed.frames {
        parts.push(format!("{fps:.0} fps  max {} ms", longest.as_millis()));
    }
    if let Some(megabytes) = speed.megabytes {
        parts.push(format!("{megabytes} MB"));
    }
    if let Some(cpu) = speed.cpu {
        parts.push(format!("CPU {:.0} %", cpu * 100.0));
    }
    parts.join("  ")
}

fn app_facts(app: &App, speed: &Speed) -> Facts {
    let window = app.window();
    let (size, scale) = (window.size(), window.scale_factor());
    let mut facts: Facts = vec![
        ("App", String::new()),
        ("Version", env!("CARGO_PKG_VERSION").into()),
        (
            "System",
            format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        ),
        (
            "Window",
            format!("{} × {}, scale {scale}", size.width, size.height),
        ),
    ];
    if let Some((fps, longest)) = speed.frames {
        let longest = longest.as_millis();
        facts.push(("Frames", format!("{fps:.0} fps, longest {longest} ms")));
    }
    if let Some(megabytes) = speed.megabytes {
        facts.push(("Memory", format!("{megabytes} MB")));
    }
    if let Some(cpu) = speed.cpu {
        facts.push(("CPU", format!("{:.0} % of one core", cpu * 100.0)));
    }
    if let Some(start) = speed.start {
        facts.push(("Start", format!("{} ms", start.as_millis())));
    }
    facts
}

fn look(app: &App) {
    let debug = app.global::<Debug>();
    STATE.with_borrow_mut(|state| {
        let Some(state) = state else { return };
        let speed = state.meter.read();
        debug.set_speed(chip(&speed).into());
        if !debug.get_open() {
            return;
        }
        let mut facts = app_facts(app, &speed);
        facts.extend(playback::facts());
        facts.extend(canvas::facts());
        // Only what changed is drawn again.
        let shown = &state.facts;
        for (n, (name, value)) in facts.iter().enumerate() {
            let fact = DebugFact {
                name: (*name).into(),
                value: value.into(),
            };
            match shown.row_data(n) {
                Some(old) if old == fact => {}
                Some(_) => shown.set_row_data(n, fact),
                None => shown.push(fact),
            }
        }
        while shown.row_count() > facts.len() {
            shown.remove(shown.row_count() - 1);
        }
    });
}

/// After the settings were read or changed.
pub fn pass(app: &App, on: bool) {
    let debug = app.global::<Debug>();
    if debug.get_on() == on {
        return;
    }
    debug.set_on(on);
    if !on {
        debug.set_open(false);
        STATE.set(None);
        return;
    }
    let facts = Rc::new(VecModel::default());
    debug.set_facts(ModelRc::from(facts.clone()));
    let (timer, weak) = (Timer::default(), app.as_weak());
    timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(app) = weak.upgrade() {
            look(&app);
        }
    });
    STATE.set(Some(State {
        _timer: timer,
        meter: Meter::new(),
        facts,
    }));
}

/// All of it, to send it to somebody.
fn text(facts: impl Iterator<Item = DebugFact>) -> String {
    let lines = facts.map(|fact| match fact.value.as_str() {
        "" => format!("\n{}\n", fact.name),
        value => format!("{}: {value}\n", fact.name),
    });
    lines.collect::<String>().trim().into()
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let debug = app.global::<Debug>();
    on!(debug.on_toggle, controller, |c, app| c
        .change_settings(|s| s.debug = !s.debug));
    on!(debug.on_look, controller, |c, app| {
        let _ = &c;
        look(&app)
    });
    on!(debug.on_copy, controller, |c, app| {
        let _ = &c;
        let text = text(app.global::<Debug>().get_facts().iter());
        if platform::share(&text) && !platform::SHARED_NOTICE.is_empty() {
            app.set_notice("Copied".into());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_all_down() {
        let fact = |name: &str, value: &str| DebugFact {
            name: name.into(),
            value: value.into(),
        };
        let facts = [
            fact("App", ""),
            fact("Version", "1"),
            fact("Song", ""),
            fact("Title", "x"),
        ];
        assert_eq!(text(facts.into_iter()), "App\nVersion: 1\n\nSong\nTitle: x");
    }

    #[test]
    fn the_chip_leaves_out_what_is_unknown() {
        assert_eq!(chip(&Speed::default()), "");
        let speed = Speed {
            frames: Some((59.7, Duration::from_millis(21))),
            megabytes: Some(80),
            ..Speed::default()
        };
        assert_eq!(chip(&speed), "60 fps  max 21 ms  80 MB");
    }
}
