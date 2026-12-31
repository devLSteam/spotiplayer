//! Tells the developers once a day that the app is used, and which parts of
//! it, and where it failed. Never what somebody hears or who it is. The user sees a note before the
//! first report and can turn it off. See `notes/usage.md`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Timer, TimerMode};
use spotiplayer_core::cloud::{self, Report};
use spotiplayer_core::settings::Settings;

use crate::account::{load, now, save};
use crate::{crash, demo, platform, private, App, Cloud, Controller, Usage, YouTube};

const FILE: &str = "usage.json";
const DAY: i64 = 24 * 60 * 60;
/// The server does not know more.
const LONGEST: i64 = 400;
/// The app has more to do while it starts.
const FIRST: Duration = Duration::from_secs(20);
const GLANCE: Duration = Duration::from_secs(10 * 60);
/// Before it tries again, in seconds.
const AGAIN: i64 = 60 * 60;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    /// The user has seen the note.
    told: bool,
    off: bool,
    /// The app was not here before.
    fresh: bool,
    /// The day of the last report, counted from 1970.
    last: Option<i64>,
    /// Used since then.
    used: BTreeSet<String>,
    /// When each was reported last.
    reported: BTreeMap<String, i64>,
}

thread_local! {
    /// Only there if this app reports at all.
    static KEPT: RefCell<Option<Kept>> = const { RefCell::new(None) };
    static TRIED: Cell<i64> = const { Cell::new(0) };
}

fn gap(last: i64, day: i64) -> i64 {
    (day - last).clamp(1, LONGEST)
}

impl Kept {
    fn is_due(&self, day: i64) -> bool {
        // Also if the clock was set back.
        self.told && !self.off && self.last != Some(day)
    }

    fn features(&self, on: &[&str], day: i64) -> BTreeMap<String, Option<i64>> {
        let used = self.used.iter().map(String::as_str);
        let all = used.chain(on.iter().copied());
        all.map(|name| {
            let last = self.reported.get(name);
            (name.to_string(), last.map(|last| gap(*last, day)))
        })
        .collect()
    }

    fn sent(&mut self, features: BTreeMap<String, Option<i64>>, day: i64) {
        self.last = Some(day);
        for name in features.into_keys() {
            self.used.remove(&name);
            self.reported.insert(name, day);
        }
    }
}

/// Settings that are not as they were at first.
fn switched_on(settings: &Settings) -> Vec<&'static str> {
    let usual = Settings::default();
    let all = [
        ("crossfade", settings.crossfade > 0),
        ("equalizer", settings.equalizer != usual.equalizer),
        ("studio", settings.studio != usual.studio),
        ("visualizer", settings.visualizer),
        ("lossless", settings.wifi_kbps > 320),
        ("local_files", settings.local_dir.is_some()),
        ("remote", settings.remote),
        ("color", !settings.accent.is_empty()),
        ("icon", !settings.icon.is_empty()),
        ("font", !settings.font.is_empty()),
    ];
    let on = all.into_iter().filter(|(_, on)| *on);
    on.map(|(name, _)| name).collect()
}

/// Notes that a part of the app was used. `name` has only small letters and
/// `_`, and `tools/metrics.html` knows what it stands for.
pub fn used(name: &str) {
    if private::active() {
        return;
    }
    KEPT.with_borrow_mut(|kept| {
        let Some(kept) = kept.as_mut().filter(|kept| !kept.off) else {
            return;
        };
        if !kept.used.contains(name) {
            kept.used.insert(name.into());
            save(FILE, kept);
        }
    });
}

fn change(act: impl FnOnce(&mut Kept)) {
    KEPT.with_borrow_mut(|kept| {
        if let Some(kept) = kept {
            act(kept);
            save(FILE, kept);
        }
    });
}

/// At once, as the app may not run for long.
fn report_crashes(c: &Controller) {
    let may = KEPT.with_borrow(|kept| kept.as_ref().is_some_and(|kept| kept.told && !kept.off));
    if may && !cfg!(debug_assertions) {
        c.worker.handle().blocking(crash::send, |_, ()| {});
    }
}

fn report(c: &Rc<Controller>, app: &App) {
    let day = now() / DAY;
    let kept = KEPT.with_borrow(Clone::clone);
    let Some(kept) = kept.filter(|kept| kept.is_due(day)) else {
        return;
    };
    // Builds of developers are nobody's installation.
    if cfg!(debug_assertions) || (now() - TRIED.get()).abs() < AGAIN {
        return;
    }
    TRIED.set(now());
    let source = if app.get_signed_in() {
        "spotify"
    } else if app.global::<YouTube>().get_alone() {
        "youtube"
    } else {
        "none"
    };
    let report = Report {
        app: env!("CARGO_PKG_VERSION"),
        source,
        account: app.global::<Cloud>().get_signed_in(),
        fresh: kept.fresh,
        gap: kept.last.map(|last| gap(last, day)),
        features: kept.features(&switched_on(&c.settings.borrow()), day),
    };
    let send = move || (cloud::report(&report), report.features);
    c.worker
        .handle()
        .blocking(send, move |_, (sent, features)| match sent {
            Ok(()) => change(|kept| kept.sent(features, day)),
            Err(e) => log::info!("cannot report the use: {e}"),
        });
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    if demo::active() {
        return;
    }
    let mut kept: Kept = load(FILE);
    if kept == Kept::default() {
        kept.fresh = !app.get_signed_in() && !controller.settings.borrow().welcomed;
        save(FILE, &kept);
    }
    let ui = app.global::<Usage>();
    ui.set_on(!kept.off);
    ui.set_open(!kept.told);
    KEPT.set(Some(kept));
    on!(ui.on_answer, controller, |_c, app, on| {
        let ui = app.global::<Usage>();
        ui.set_on(on);
        ui.set_open(false);
        change(|kept| {
            kept.told = true;
            kept.off = !on;
            if !on {
                kept.used.clear();
                crash::forget();
            }
        });
    });
    report_crashes(controller);
    let weak = Rc::downgrade(controller);
    let look = move || {
        if let Some(c) = weak.upgrade() {
            if let Some(app) = c.app.upgrade() {
                report_crashes(&c);
                report(&c, &app);
            }
        }
    };
    Timer::single_shot(FIRST, look.clone());
    platform::on_return(look.clone());
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, GLANCE, look);
    // Runs as long as the app.
    std::mem::forget(timer);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_once_a_day_and_only_if_allowed() {
        let mut kept = Kept::default();
        assert!(!kept.is_due(100));
        kept.told = true;
        assert!(kept.is_due(100));
        kept.sent(BTreeMap::new(), 100);
        assert!(!kept.is_due(100));
        assert!(kept.is_due(101));
        kept.off = true;
        assert!(!kept.is_due(101));
    }

    #[test]
    fn says_how_long_ago_each_was_used() {
        let mut kept = Kept::default();
        kept.used.insert("desk".into());
        let first = kept.features(&["crossfade"], 100);
        assert_eq!(first["desk"], None);
        assert_eq!(first["crossfade"], None);
        // Used while the report was on its way.
        kept.used.insert("jam".into());
        kept.sent(first, 100);
        let second = kept.features(&["crossfade"], 103);
        assert_eq!(second.len(), 2);
        assert_eq!(second["jam"], None);
        assert_eq!(second["crossfade"], Some(3));
        assert_eq!(gap(100, 9000), LONGEST);
        assert_eq!(gap(100, 90), 1);
    }

    /// The numbers show a name for all of them.
    #[test]
    fn knows_which_settings_are_on() {
        assert!(switched_on(&Settings::default()).is_empty());
        let all = Settings {
            crossfade: 3,
            equalizer: [1.0; 6],
            visualizer: true,
            wifi_kbps: 1411,
            local_dir: Some("/".into()),
            remote: true,
            accent: "a".into(),
            icon: "a".into(),
            font: "a".into(),
            studio: spotiplayer_core::studio::Studio {
                tempo: 0.8,
                ..Default::default()
            },
            ..Default::default()
        };
        let on = switched_on(&all);
        assert_eq!(on.len(), 10);
        let page = include_str!("../../tools/metrics.html");
        for name in on {
            assert!(page.contains(&format!("{name}: '")), "{name}");
        }
    }
}
