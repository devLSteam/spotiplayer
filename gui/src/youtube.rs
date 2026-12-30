//! Using YouTube Music instead of Spotify, and moving from there.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use slint::ComponentHandle;
use spotiplayer_core::{local, youtube, Error};
use spotiplayer_player::Command;

use crate::worker::Handle;
use crate::{
    account, cache, demo, library, pages, platform, playback, App, Client, Controller, YouTube,
};

/// Before it goes on after an error, as Spotify may have had enough.
const PAUSE: Duration = Duration::from_secs(15 * 60);
/// So many names of missing songs are shown.
const NAMES: usize = 10;

fn path() -> PathBuf {
    platform::token_path().with_file_name("youtube.json")
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    if !demo::active() {
        youtube::restore(&path());
        local::restore(&platform::token_path().with_file_name("local.json"));
    }
    let ui = app.global::<YouTube>();
    ui.set_signed_in(youtube::is_signed_in());
    let alone = controller.settings.borrow().without_spotify;
    ui.set_alone(alone);
    controller.worker.set_without_spotify(alone);
    if app.get_signed_in() {
        give_way(controller, app);
    } else if alone {
        account::sync(controller, app, false);
    }
    on!(ui.on_set_alone, controller, |c, app, alone| {
        set_alone(&c, &app, alone);
        match alone {
            true => account::sync(&c, &app, true),
            false => {
                account::forget();
                pages::library_changed(&app);
            }
        }
    });
    on!(ui.on_open_site, controller, |c, app| {
        if let Err(e) = platform::open_url("https://music.youtube.com") {
            app.set_message(e.to_string().into());
        }
    });
    on!(ui.on_login, controller, |c, app, cookie| {
        app.global::<YouTube>().set_busy(true);
        let work = move || youtube::sign_in(&cookie, &path());
        c.worker.handle().blocking(work, |app, done| {
            app.global::<YouTube>().set_busy(false);
            match done {
                Ok(()) => changed(app),
                Err(e) => app.set_message(e.to_string().into()),
            }
        });
    });
    on!(ui.on_logout, controller, |c, app| {
        match youtube::sign_out(&path()) {
            Ok(()) => changed(&app),
            Err(e) => app.set_message(e.to_string().into()),
        }
    });
}

/// Shows the library with or without the lists from there.
fn changed(app: &App) {
    app.global::<YouTube>()
        .set_signed_in(youtube::is_signed_in());
    // Nobody asked to sign in to Spotify.
    if app.get_signed_in() || app.global::<YouTube>().get_alone() {
        playback::with_controller(|c| account::sync(c, app, true));
    }
}

fn set_alone(c: &Controller, app: &App, alone: bool) {
    app.global::<YouTube>().set_alone(alone);
    c.worker.set_without_spotify(alone);
    c.change_settings(|settings| settings.without_spotify = alone);
    // Liked Songs and searches are others now.
    c.worker.handle().blocking(cache::clear, |_, ()| {});
}

/// Somebody is signed in to Spotify, so what they have here moves there.
pub fn give_way(c: &Rc<Controller>, app: &App) {
    static MOVING: AtomicBool = AtomicBool::new(false);
    if demo::active() {
        return;
    }
    if app.global::<YouTube>().get_alone() {
        set_alone(c, app, false);
        account::forget();
        account::forget_youtube();
        for (list, _) in library::kept() {
            if youtube::is(&list.uri) {
                library::remove(app, list.id);
            }
        }
        // Nor does it stay in the player or in the search.
        playback::send(Command::Stop);
        let client = app.global::<Client>();
        client.set_query(Default::default());
        client.set_search_filter(0);
        client.invoke_search(Default::default());
        let clear = || std::fs::remove_dir_all(playback::youtube_folder());
        c.worker.handle().blocking(clear, |_, _| {});
        pages::library_changed(app);
    }
    let nothing = local::is_empty() && !youtube::is_signed_in();
    if nothing || MOVING.swap(true, Ordering::Relaxed) {
        return;
    }
    app.set_notice("Moving your music to Spotify…".into());
    let handle = c.worker.handle();
    c.worker.handle().spawn(async move {
        move_all(&handle).await;
        MOVING.store(false, Ordering::Relaxed);
    });
}

async fn move_all(handle: &Handle) {
    // Ends when somebody signs out.
    while let Ok(client) = handle.client().await {
        let moved = async {
            let taken = tokio::task::spawn_blocking(take_from_account).await;
            taken.unwrap_or_else(|e| Err(Error::Other(e.to_string())))?;
            local::move_to(&client).await
        };
        match moved.await {
            Ok(missing) => return handle.run(move |app| moved_all(app, &missing)),
            Err(e) => log::warn!("cannot move everything to Spotify yet: {e}"),
        }
        tokio::time::sleep(PAUSE).await;
    }
}

fn take_from_account() -> spotiplayer_core::Result<()> {
    if !youtube::is_signed_in() {
        return Ok(());
    }
    match local::take_from_account() {
        // There is no way to get it any more.
        Ok(()) | Err(Error::SignIn(_)) => youtube::sign_out(&path()),
        Err(e) => Err(e),
    }
}

fn moved_all(app: &App, missing: &[String]) {
    app.set_notice("Your music is on Spotify now".into());
    if !missing.is_empty() {
        let names = missing[..missing.len().min(NAMES)].join("\n");
        let more = missing.len().saturating_sub(NAMES);
        let more = match more {
            0 => String::new(),
            more => format!("\nand {more} more"),
        };
        app.set_message(format!("Not found on Spotify:\n{names}{more}").into());
    }
    changed(app);
}
