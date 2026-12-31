//! What the buttons of the window do, except for those of the player and the
//! pages, which have their own.

use std::rc::Rc;

use slint::ComponentHandle;
use spotiplayer_core::settings::PACES;
use spotiplayer_core::{naming, FormatPreference, Quality};

use crate::{
    account, boards, jam, library, menu, pages, platform, playback, App, Controller, Sound,
};

/// Order of the format chips in the UI.
pub const FORMATS: [FormatPreference; 4] = [
    FormatPreference::Best,
    FormatPreference::Flac,
    FormatPreference::Ogg,
    FormatPreference::Mp3,
];

/// Order of the quality chips in the UI.
pub const QUALITIES: [Quality; 4] = [Quality::Best, Quality::High, Quality::Normal, Quality::Low];

/// Order of the choices for streaming in the UI. The last one is lossless.
pub const BITRATES: [u32; 4] = [96, 160, 320, 1411];

/// And of the space for what was streamed, in megabytes.
pub const CACHES: [u32; 4] = [0, 500, 2000, 5000];

/// And of the time one song goes over into the next, in seconds.
pub const CROSSFADES: [u32; 5] = [0, 3, 6, 9, 12];

/// Of the equalizer, as named in the UI.
pub const PRESETS: [spotiplayer_player::Gains; 6] = [
    [0.0; 6],
    [6.0, 4.0, 1.0, 0.0, 0.0, 0.0],
    [0.0, 0.0, 0.0, 1.0, 4.0, 6.0],
    [-4.0, -2.0, 1.0, 4.0, 4.0, 0.0],
    [5.0, 2.0, -1.0, 0.0, 2.0, 5.0],
    [1.0, 1.0, 0.0, -1.0, -3.0, -4.0],
];

pub fn connect(app: &App, controller: &Rc<Controller>) {
    connect_lists(app, controller);
    connect_account(app, controller);
    connect_settings(app, controller);
    connect_sound(app, controller);
    connect_library(controller);
}

/// Links, lists and their downloads.
fn connect_lists(app: &App, controller: &Rc<Controller>) {
    on!(app.on_add_links, controller, |c, app, text| c
        .add_links(&app, &text));
    on!(app.on_open_collection, controller, |c, app, id| c
        .open(&app, id));
    on!(app.on_download_all, controller, |c, app, id| c
        .download_from(&app, id, None));
    on!(app.on_check_new, controller, |c, app| c.check_new(&app));
    on!(app.on_retry_failed, controller, |c, app, id| {
        // Ids start at 1.
        for (id, tracks) in library::failed((id > 0).then_some(id)) {
            c.download_from(&app, id, Some(&tracks));
        }
    });
    on!(app.on_rows_shown, controller, |c, app, first, last| {
        let id = app.get_open().id;
        library::set_visible(&app, id, first.max(0) as usize, last.max(0) as usize)
    });
    on!(app.on_selecting_changed, controller, |c, app, id, on| {
        library::set_selecting(&app, id, on)
    });
    on!(app.on_toggle_selected, controller, |c, app, id| {
        library::toggle_selected(&app, id)
    });
    on!(app.on_select_all, controller, |c, app, id| {
        library::select_all(&app, id)
    });
    on!(app.on_download_selected, controller, |c, app, id| {
        let tracks = library::selected(id);
        if !tracks.is_empty() && c.has_space(&app, id, Some(&tracks)) {
            library::set_selecting(&app, id, false);
            let tracks = library::enqueue(&app, id, Some(&tracks));
            c.download(&app, tracks)
        }
    });
    on!(app.on_play_selected_next, controller, |c, app, id| {
        let picked = library::selected(id);
        let items = library::items(id).map_or_else(Vec::new, |(_, items)| items);
        let items = items.into_iter().filter(|(id, _)| picked.contains(id));
        let items: Vec<_> = items.map(|(_, item)| item).collect();
        if !items.is_empty() {
            library::set_selecting(&app, id, false);
            menu::enqueue_next(&app, items);
        }
    });
    app.on_matches(|id, text| library::matches(id, &text));
    on!(app.on_download_track, controller, |c, app, id| {
        let tracks = library::enqueue_track(&app, id);
        c.download(&app, tracks)
    });
    on!(app.on_stop, controller, |c, app| c.stop());
}

/// Signing in and out.
fn connect_account(app: &App, controller: &Rc<Controller>) {
    on!(
        app.on_account_changed,
        controller,
        |c, app| if app.get_signed_in() {
            crate::youtube::give_way(&c, &app);
            c.check_followed(&app);
            pages::signed_in(&c, &app);
            crate::notes::account_changed(&c, &app)
        } else {
            account::forget();
            boards::forget(&app);
            crate::people::forget();
            crate::notes::account_changed(&c, &app);
            playback::forget_devices(&app);
            jam::forget(&app);
            pages::library_changed(&app)
        }
    );
    on!(app.on_login, controller, |c, app| c.worker.login(c.token()));
    on!(app.on_logout, controller, |c, app| c.worker.logout());
}

/// The settings for downloads.
fn connect_settings(app: &App, controller: &Rc<Controller>) {
    on!(app.on_format_selected, controller, |c, app, index| {
        c.change_settings(|s| s.format = FORMATS[index as usize])
    });
    on!(app.on_quality_selected, controller, |c, app, index| {
        c.change_settings(|s| s.quality = QUALITIES[index as usize])
    });
    on!(app.on_write_tags_toggled, controller, |c, app| {
        c.change_settings(|s| s.write_tags = !s.write_tags)
    });
    on!(app.on_pause_selected, controller, |c, app, index| {
        c.change_settings(|s| {
            // The first choice is none.
            let pace = (index as usize).checked_sub(1).map(|index| PACES[index]);
            s.pace = pace.is_some();
            s.pace_seconds = pace.unwrap_or(s.pace_seconds);
        })
    });
    on!(app.on_skip_existing_toggled, controller, |c, app| {
        c.change_settings(|s| s.skip_existing = !s.skip_existing)
    });
    on!(app.on_playlist_file_toggled, controller, |c, app| {
        c.change_settings(|s| s.playlist_file = !s.playlist_file)
    });
    on!(app.on_lyrics_toggled, controller, |c, app| {
        c.change_settings(|s| s.lyrics = !s.lyrics)
    });
    on!(app.on_notify_toggled, controller, |c, app| {
        c.change_settings(|s| s.notify = !s.notify)
    });
    on!(app.on_wifi_only_toggled, controller, |c, app| {
        c.change_settings(|s| s.wifi_only = !s.wifi_only)
    });
    on!(app.on_pattern_edited, controller, |c, app, text| {
        // While it is not usable, keep the old one.
        if naming::check_pattern(&text).is_ok() {
            c.change_settings(|s| s.pattern = text.as_str().into());
        }
        app.set_pattern_hint(pattern_hint(&text).into())
    });
    on!(app.on_limit_edited, controller, |c, app, text| {
        c.change_settings(|s| s.limit = text.trim().parse().unwrap_or(0))
    });
    on!(app.on_output_edited, controller, |c, app, text| {
        let text = text.trim();
        // While the field is empty, keep the old folder.
        if !text.is_empty() {
            c.change_settings(|s| s.output_dir = Some(text.into()));
        }
    });
    on!(app.on_choose_folder, controller, |c, app| {
        let chosen = c.settings.borrow().output_dir.clone();
        let c = c.clone();
        let title = "Choose the download folder";
        platform::choose_folder(title, chosen.as_deref(), move |folder| {
            c.change_settings(|s| s.output_dir = Some(folder))
        });
    });
}

/// What the library and the system ask for by themselves.
fn connect_library(controller: &Rc<Controller>) {
    let c = controller.clone();
    library::on_playlist(move |id| c.save_playlist(id));
    let c = controller.clone();
    library::on_covers(move |covers| c.worker.load_track_covers(covers));
    let c = controller.clone();
    library::on_new(move |id, tracks| {
        let Some(app) = c.app.upgrade() else { return };
        c.worker
            .load_details(id, library::without_details(id), c.token());
        // What was never downloaded is not to start by itself.
        if library::find(id).is_some_and(|collection| collection.saved || collection.follow) {
            c.download_from(&app, id, Some(&tracks));
        }
    });
    let c = controller.clone();
    library::on_finished(move || c.finished());
    // Shared links are only shown, as nobody asked to download them yet.
    let c = controller.clone();
    platform::on_shared(move |text| {
        if let Some(app) = c.app.upgrade() {
            c.add_links(&app, &text);
        }
    });
}

/// The settings of the player.
fn connect_sound(app: &App, controller: &Rc<Controller>) {
    let sound = app.global::<Sound>();
    macro_rules! on {
        ($setter:ident, |$settings:ident $(, $arg:ident)*| $change:expr) => {{
            let c = controller.clone();
            sound.$setter(move |$($arg),*| c.change_settings(|$settings| $change));
        }};
    }
    on!(on_set_wifi, |s, i| s.wifi_kbps = BITRATES[i as usize]);
    on!(on_set_mobile, |s, i| s.mobile_kbps = BITRATES[i as usize]);
    on!(on_set_cache, |s, i| s.cache_mb = CACHES[i as usize]);
    on!(on_set_crossfade, |s, i| s.crossfade =
        CROSSFADES[i as usize]);
    on!(on_set_preset, |s, i| s.equalizer = PRESETS[i as usize]);
    on!(on_set_gain, |s, band, gain| s.equalizer[band as usize] =
        gain.round());
    on!(on_toggle_normalise, |s| s.normalise = !s.normalise);
    on!(on_forget_local, |s| s.local_dir = None);
    let c = controller.clone();
    sound.on_choose_local(move || {
        let chosen = c.settings.borrow().local_dir.clone();
        let c = c.clone();
        let title = "Choose the folder with your local files";
        platform::choose_folder(title, chosen.as_deref(), move |folder| {
            c.change_settings(|s| s.local_dir = Some(folder))
        });
    });
}

pub fn pattern_hint(pattern: &str) -> String {
    match naming::example(pattern) {
        Ok(example) => format!("Example: {example}"),
        Err(problem) => problem.to_string(),
    }
}
