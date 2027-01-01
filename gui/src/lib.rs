//! Graphical front end. The UI lives in `ui/`; [`worker`] does the network
//! work on its own thread and reports back through the event loop.

/// Lets a function answer a callback of the window. It gets the controller and
/// the app, if they still exist, and what the callback says.
macro_rules! on {
    ($from:ident.$callback:ident, $controller:expr, |$c:ident, $app:ident $(, $arg:ident)*| $body:expr) => {{
        let $c = $controller.clone();
        $from.$callback(move |$($arg),*| {
            let Some($app) = $c.app.upgrade() else { return };
            let _ = &$app;
            $body;
        });
    }};
}

mod account;
mod artwork;
mod backdrop;
mod backup;
mod boards;
mod cache;
mod callbacks;
mod canvas;
mod clip;
mod cloud;
mod connect;
mod controller;
mod covers;
mod crash;
// Phones only need the drawing part.
mod car;
mod debug;
#[cfg_attr(target_os = "android", allow(dead_code, unused_imports))]
mod demo;
mod desk;
mod diary;
mod drama;
mod frame;
mod glow;
mod jam;
mod jump;
pub mod library;
mod local;
mod look;
mod marks;
mod menu;
mod mini;
mod mix;
mod notes;
mod pages;
mod party;
mod people;
mod platform;
mod playback;
mod private;
mod recap;
mod scenes;
mod screen;
mod scrobble;
mod sharing;
mod smart;
mod social;
mod source;
mod stats;
mod store;
mod studio;
mod tempo;
mod together;
mod update;
mod usage;
mod visualizer;
mod visuals;
mod widgets;
mod wishes;
mod worker;
mod youtube;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use slint::ComponentHandle;
use spotiplayer_core::auth::Auth;
use spotiplayer_core::settings::Settings;

use controller::{preferences, Controller};
use worker::Worker;

slint::include_modules!();

/// Runs with made-up music and without an account.
#[cfg(not(target_os = "android"))]
pub fn run_demo() -> Result<(), slint::PlatformError> {
    demo::prepare().map_err(|e| slint::PlatformError::Other(e.to_string()))?;
    run()
}

pub fn run() -> Result<(), slint::PlatformError> {
    #[cfg(not(target_os = "android"))]
    if !platform::begin() {
        return Ok(());
    }
    crash::watch();
    if !demo::active() {
        platform::protect_sign_ins();
    }
    let started = std::time::Instant::now();
    let app = App::new()?;
    {
        look::prepare();
        stats::connect(&app, started);
    }
    platform::integrate(&app);
    let auth = Auth::new(platform::token_path());
    let signed_in = auth.is_signed_in();
    let signed_in = signed_in || demo::active();
    app.set_signed_in(signed_in);
    if app.get_signed_in() {
        worker::show_saved_profile(&app);
    }
    app.set_version(env!("CARGO_PKG_VERSION").into());
    app.set_folder_is_path(platform::FOLDER_IS_PATH);
    library::attach(&app);

    let saved = platform::settings_path().with_file_name("library.json");
    let (next_id, next_track, covers) = library::restore(&app, saved);

    let settings = Settings::load(&platform::settings_path());
    let followed = slint::Timer::default();
    let controller = Rc::new(Controller {
        app: app.as_weak(),
        preferences: Arc::new(std::sync::Mutex::new(preferences(&settings))),
        settings: RefCell::new(settings),
        worker: Worker::new(app.as_weak(), auth, next_track),
        cancel: RefCell::default(),
        next_id: Cell::new(next_id),
        stopped: Cell::new(false),
        space_warned: Cell::new(false),
    });
    controller.show_settings();
    controller.worker.load_covers(covers);
    callbacks::connect(&app, &controller);
    jump::connect(&app, &controller);
    {
        controller.pass_preferences();
        wishes::connect(&app, &controller);
        recap::connect(&app, &controller);
        studio::connect(&app, &controller);
        desk::connect(&app, &controller);
        frame::connect(&app, &controller);
        party::connect(&app, &controller);
        people::connect(&app, &controller);
        notes::connect(&app, &controller);
        social::connect(&app, &controller);
        visualizer::connect(&app, &controller);
        mini::connect(&app);
        menu::connect(&app, &controller);
        account::restore();
        drama::restore();
        drama::connect(&app);
        pages::connect(&app, &controller);
        mix::connect(&app, &controller);
        look::connect(&app, &controller);
        debug::connect(&app, &controller);
        backdrop::connect(&app, &controller);
        backup::connect(&app, &controller);
        cloud::connect(&app, &controller);
        update::connect(&app, &controller);
        youtube::connect(&app, &controller);
        usage::connect(&app, &controller);
        scrobble::connect(&app);
        playback::start(&app, &controller);
        #[cfg(target_os = "android")]
        {
            let c = controller.clone();
            platform::on_wanted(move |what| {
                if let Some(app) = c.app.upgrade() {
                    if widgets::wanted(&c, &app, &what) {
                        usage::used("widgets");
                    } else {
                        usage::used("car");
                        car::wanted(&c, &app, &what);
                    }
                }
            });
        }
        let playback = app.global::<Playback>();
        controller.pass_preferences();
        let weak = Rc::downgrade(&controller);
        let check = move || {
            if let Some((c, app)) = weak
                .upgrade()
                .and_then(|c| Some((c.clone(), c.app.upgrade()?)))
            {
                c.check_followed(&app);
            }
        };
        slint::Timer::single_shot(Duration::from_secs(5), check.clone());
        followed.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(60 * 60),
            check,
        );
        playback.set_volume(controller.settings.borrow().volume);
        playback.invoke_set_volume(playback.get_volume());
    }

    #[cfg(target_os = "android")]
    app.run()?;
    #[cfg(not(target_os = "android"))]
    platform::run(&app)?;
    controller.stop();
    library::save();
    {
        playback::save();
        let volume = app.global::<Playback>().get_volume();
        if volume != controller.settings.borrow().volume {
            controller.change_settings(|s| s.volume = volume);
        }
    }
    cloud::leave(&controller);
    #[cfg(not(target_os = "android"))]
    platform::end();
    Ok(())
}

/// Keeps the system informed about work that must survive in the background.
fn update_work(app: &App) {
    thread_local! {
        static LAST: RefCell<Option<String>> = const { RefCell::new(None) };
    }
    let work = if app.get_signing_in()
        || app.global::<Cloud>().get_waiting()
        || app.global::<Notes>().get_waiting()
    {
        Some("Waiting for the sign-in".to_string())
    } else if app.get_busy() {
        Some(app.get_summary().to_string())
    } else {
        None
    };
    LAST.with_borrow_mut(|last| {
        if *last != work {
            platform::set_work(work.as_deref());
            *last = work;
        }
    });
}
