//! Asks from time to time whether there is a new version, and installs it if
//! the user wants that.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, VecModel};
use spotiplayer_core::update::{self, Update, PAGE};
use spotiplayer_core::{CancellationToken, Error};

use crate::account::{load, now, save};
use crate::{demo, platform, App, Controller};

const FILE: &str = "update.json";
/// In seconds.
const EVERY: i64 = 12 * 60 * 60;
/// How long "Later" is.
const LATER: i64 = 24 * 60 * 60;
/// The app has more to do while it starts.
const FIRST: Duration = Duration::from_secs(8);

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    /// The version the user does not want yet, and until when.
    later: String,
    until: i64,
}

thread_local! {
    static CANCEL: RefCell<CancellationToken> = RefCell::default();
}

fn show(app: &App, update: Update) {
    let ui = app.global::<crate::Update>();
    let kept: Kept = load(FILE);
    let wanted = kept.later != update.version || kept.until <= now();
    ui.set_version(update.version.into());
    let news = update.news.into_iter().map(SharedString::from);
    ui.set_news(ModelRc::new(VecModel::from_iter(news)));
    if wanted && !ui.get_busy() {
        ui.set_problem(SharedString::default());
        ui.set_open(true);
    }
}

fn look(c: &Rc<Controller>) {
    let ask = || update::look(env!("CARGO_PKG_VERSION"));
    c.worker.handle().blocking(ask, |app, found| match found {
        Ok(Some(update)) => show(app, update),
        Ok(None) => {}
        Err(e) => log::info!("cannot ask for a new version: {e}"),
    });
}

fn failed(app: &App, error: &Error) {
    let ui = app.global::<crate::Update>();
    ui.set_busy(false);
    if !matches!(error, Error::Cancelled) {
        log::warn!("cannot update: {error}");
        ui.set_problem("That did not work".into());
    }
}

/// Fetches the new version and lets the system take it.
fn install(c: &Rc<Controller>, app: &App) {
    let ui = app.global::<crate::Update>();
    let Some((name, to)) = platform::update_file() else {
        // Whoever built it does that again.
        ui.set_open(false);
        if let Err(e) = platform::open_url(PAGE) {
            log::warn!("cannot open a browser: {e}");
        }
        return;
    };
    let cancel = CancellationToken::new();
    CANCEL.set(cancel.clone());
    ui.set_problem(SharedString::default());
    ui.set_progress(0.0);
    ui.set_busy(true);
    let version = ui.get_version().to_string();
    let weak = app.as_weak();
    let last = std::cell::Cell::new(0.0);
    let progress = move |part: f32| {
        // Not for every few bytes.
        if part - last.get() >= 0.01 || part >= 1.0 {
            last.set(part);
            let _ = weak.upgrade_in_event_loop(move |app| {
                app.global::<crate::Update>().set_progress(part);
            });
        }
    };
    let fetch = move || -> Result<PathBuf, Error> {
        update::fetch(&version, name, &to, &cancel, progress)?;
        Ok(to)
    };
    c.worker.handle().blocking(fetch, |app, fetched| {
        let done = fetched.and_then(|file| platform::install_update(&file));
        match done {
            Ok(()) => {
                let ui = app.global::<crate::Update>();
                ui.set_busy(false);
                ui.set_open(false);
            }
            Err(e) => failed(app, &e),
        }
    });
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let ui = app.global::<crate::Update>();
    on!(ui.on_install, controller, |c, app| install(&c, &app));
    on!(ui.on_later, controller, |_c, app| {
        let ui = app.global::<crate::Update>();
        CANCEL.with_borrow(CancellationToken::cancel);
        ui.set_open(false);
        let later = ui.get_version().into();
        let until = now() + LATER;
        save(FILE, &Kept { later, until });
    });
    if demo::active() {
        return;
    }
    platform::after_update();
    let c = Rc::downgrade(controller);
    let look = move || {
        if let Some(c) = c.upgrade() {
            look(&c);
        }
    };
    Timer::single_shot(FIRST, look.clone());
    let timer = Timer::default();
    let every = Duration::from_secs(EVERY as u64);
    timer.start(slint::TimerMode::Repeated, every, look);
    // Runs as long as the app.
    std::mem::forget(timer);
}
