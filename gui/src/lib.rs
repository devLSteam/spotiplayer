//! Graphical front end. The UI lives in `ui/`; [`worker`] does the network
//! work on its own thread and reports back through the event loop.

mod account;
mod artwork;
mod backup;
mod boards;
mod cache;
mod canvas;
mod connect;
mod covers;
// Phones only need the drawing part.
mod car;
#[cfg_attr(target_os = "android", allow(dead_code, unused_imports))]
mod demo;
mod diary;
mod drama;
mod jam;
pub mod library;
mod look;
mod marks;
mod menu;
mod mini;
mod mix;
mod pages;
mod platform;
mod playback;
mod private;
mod recap;
mod scenes;
mod screen;
mod sharing;
mod smart;
mod source;
mod stats;
mod store;
mod studio;
mod tempo;
mod together;
mod visualizer;
mod visuals;
mod widgets;
mod wishes;
mod worker;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use slint::ComponentHandle;
use slint::ModelRc;
use spotiplayer_core::auth::Auth;
use spotiplayer_core::settings::Settings;
use spotiplayer_core::settings::PACES;
use spotiplayer_core::uri::is_spotify_link;
use spotiplayer_core::uri::{expand_short_link, is_short_link};
use spotiplayer_core::{
    naming, playlist, CancellationToken, FormatPreference, Lookup, Options, Quality,
};

use worker::{Downloads, Queued, Worker};

// Only the new app has a player.

slint::include_modules!();

/// Order of the format chips in the UI.
const FORMATS: [FormatPreference; 4] = [
    FormatPreference::Best,
    FormatPreference::Flac,
    FormatPreference::Ogg,
    FormatPreference::Mp3,
];

/// Order of the quality chips in the UI.
const QUALITIES: [Quality; 4] = [Quality::Best, Quality::High, Quality::Normal, Quality::Low];

/// Order of the choices for streaming in the UI. The last one is lossless.
const BITRATES: [u32; 4] = [96, 160, 320, 1411];
/// And of the space for what was streamed, in megabytes.
const CACHES: [u32; 4] = [0, 500, 2000, 5000];
/// And of the time one song goes over into the next, in seconds.
const CROSSFADES: [u32; 5] = [0, 3, 6, 9, 12];
/// Of the equalizer, as named in the UI.
const PRESETS: [spotiplayer_player::Gains; 6] = [
    [0.0; 6],
    [6.0, 4.0, 1.0, 0.0, 0.0, 0.0],
    [0.0, 0.0, 0.0, 1.0, 4.0, 6.0],
    [-4.0, -2.0, 1.0, 4.0, 4.0, 0.0],
    [5.0, 2.0, -1.0, 0.0, 2.0, 5.0],
    [1.0, 1.0, 0.0, -1.0, -3.0, -4.0],
];

struct Controller {
    app: slint::Weak<App>,
    settings: RefCell<Settings>,
    worker: Worker,
    /// Shared by everything started since the last stop.
    cancel: RefCell<CancellationToken>,
    next_id: Cell<i32>,
    /// The user stopped the downloads, so their end is no news.
    stopped: Cell<bool>,
    /// The user knows that the space may not suffice.
    space_warned: Cell<bool>,
    preferences: playback::SharedPreferences,
}

/// Kept free for the system and the temporary copies.
const SPARE_SPACE: u64 = 100 * 1024 * 1024;

impl Controller {
    fn token(&self) -> CancellationToken {
        self.cancel.borrow().clone()
    }

    fn stop(&self) {
        self.stopped.set(true);
        self.cancel.replace(CancellationToken::new()).cancel();
    }

    fn change_settings(&self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings.borrow_mut());
        self.pass_preferences();
        self.show_settings();
        if let Err(e) = self.settings.borrow().save(&platform::settings_path()) {
            if let Some(app) = self.app.upgrade() {
                app.set_message(format!("Could not save the settings: {e}").into());
            }
        }
    }

    /// Tells the player about the settings.
    fn pass_preferences(&self) {
        let settings = self.settings.borrow();
        *self.preferences.lock().unwrap_or_else(|e| e.into_inner()) = preferences(&settings);
        self.worker.set_cache(settings.cache_mb);
        playback::set_sound(settings.crossfade, settings.equalizer);
        together::set_lag(settings.lag_ms);
        if let Some(app) = self.app.upgrade() {
            studio::pass(&app, &settings.studio);
        }
    }

    fn show_settings(&self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let settings = self.settings.borrow();
        let format = FORMATS.iter().position(|f| *f == settings.format);
        app.set_format(format.unwrap_or(0) as i32);
        let quality = QUALITIES.iter().position(|q| *q == settings.quality);
        app.set_quality(quality.unwrap_or(0) as i32);
        library::set_choice(&app, settings.format, settings.quality);
        app.set_write_tags(settings.write_tags);
        app.set_pause(match settings.pace {
            true => {
                1 + PACES
                    .iter()
                    .position(|p| *p == settings.pace_seconds)
                    .unwrap_or(0) as i32
            }
            false => 0,
        });
        app.set_skip_existing(settings.skip_existing);
        app.set_playlist_file(settings.playlist_file);
        app.set_lyrics(settings.lyrics);
        app.set_notify(settings.notify);
        app.set_wifi_only(settings.wifi_only);
        app.set_pattern(settings.pattern.as_str().into());
        app.set_pattern_hint(pattern_hint(&settings.pattern).into());
        app.set_limit(match settings.limit {
            0 => Default::default(),
            limit => limit.to_string().into(),
        });
        {
            let sound = app.global::<Sound>();
            let nearest = |choices: &[u32], value| {
                let near = |index: &usize| choices[*index].abs_diff(value);
                (0..choices.len()).min_by_key(near).unwrap_or(0) as i32
            };
            sound.set_wifi(nearest(&BITRATES, settings.wifi_kbps));
            sound.set_mobile(nearest(&BITRATES, settings.mobile_kbps));
            sound.set_cache(nearest(&CACHES, settings.cache_mb));
            sound.set_normalise(settings.normalise);
            sound.set_crossfade(nearest(&CROSSFADES, settings.crossfade));
            sound.set_gains(ModelRc::from(settings.equalizer));
            let preset = PRESETS
                .iter()
                .position(|gains| *gains == settings.equalizer);
            sound.set_preset(preset.map_or(-1, |preset| preset as i32));
            look::show(&app, &settings);
        }
        app.set_output(platform::folder_label(settings.output_dir.as_deref()).into());
    }

    fn limit(&self) -> usize {
        match self.settings.borrow().limit {
            0 => usize::MAX,
            limit => limit,
        }
    }

    fn new_id(&self) -> i32 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        id
    }

    fn download_track(&self, app: &App, id: i32) {
        let tracks = library::enqueue_track(app, id);
        self.download(app, tracks);
    }

    /// Shows a collection and loads what is not known about it yet.
    fn open(&self, app: &App, id: i32) {
        library::open(app, id);
        pages::opened(app, id);
        // Nobody asked to sign in.
        if app.get_signed_in() {
            let unknown = library::without_details(id);
            if !unknown.is_empty() {
                self.worker.load_details(id, unknown, self.token());
            }
        }
    }

    /// Looks for new tracks in everything that can grow.
    fn check_new(self: &Rc<Self>, app: &App) {
        pages::refresh(self, app);
        let lists = library::growing();
        app.set_message(Default::default());
        if lists.is_empty() {
            app.set_notice("There are no playlists, artists or podcasts to check".into());
            return;
        }
        app.set_notice(Default::default());
        app.set_checking(true);
        self.worker.update(lists, self.limit(), self.token());
    }

    /// Whether new songs of a list are downloaded without asking.
    fn toggle_follow(&self, app: &App, id: i32) {
        let Some(list) = library::find(id) else {
            return;
        };
        library::keep(app, id);
        library::set_follow(app, id, !list.follow);
        if list.follow {
            app.set_notice("New songs are not downloaded any more".into());
        } else {
            app.set_notice("New songs are downloaded twice a day while the app runs".into());
            self.download_from(app, id, None);
        }
    }

    /// Looks for new songs in the lists the user wants to have complete, but
    /// not more often than Spotify may like.
    fn check_followed(&self, app: &App) {
        const PAUSE: i64 = 12 * 60 * 60;
        let lists = library::followed();
        if app.get_signed_in() && !lists.is_empty() && account::is_due(PAUSE) {
            self.worker
                .update_followed(lists, self.limit(), self.token());
        }
    }

    /// Downloads the given tracks of a collection, or all that are left.
    fn download_from(&self, app: &App, id: i32, only: Option<&[i32]>) {
        // Lists that were only opened so far are there as a whole.
        let first = match only {
            None if self.limit() < usize::MAX => library::first(id, self.limit()),
            _ => Vec::new(),
        };
        let only = only.or((!first.is_empty()).then_some(first.as_slice()));
        if self.has_space(app, id, only) {
            let tracks = library::enqueue(app, id, only);
            self.download(app, tracks);
        }
    }

    /// Looks up the links; `start` also downloads them.
    fn add_links(self: &Rc<Self>, app: &App, text: &str) {
        if jam::invited(self, app, text)
            || sharing::invited(self, app, text)
            || pages::opened_page(self, app, text)
        {
            return;
        }
        let limit = self.limit();
        let links = links_in(text);
        if let [link] = links.as_slice() {
            if is_short_link(link) {
                return self.open_short_link(link.clone());
            }
        }
        // Say so right away instead of after the sign-in.
        app.set_message(if links.is_empty() {
            format!("This is not a Spotify link: {}", text.trim()).into()
        } else {
            Default::default()
        });
        let mut first = None;
        for link in links {
            let id = self.new_id();
            library::add(app, id, &link);
            first = first.or(Some(id));
            self.worker.open(id, link, limit, self.token());
        }
        if let Some(id) = first {
            library::open(app, id);
            pages::opened(app, id);
        }
    }

    /// Only what it stands for tells whether it is music or an invite.
    fn open_short_link(&self, link: String) {
        self.worker.handle().blocking(
            move || expand_short_link(&link).map_err(|e| e.to_string()),
            move |app, target| match target {
                Ok(target) => playback::with_controller(|c| c.add_links(app, &target)),
                Err(e) => app.set_message(e.into()),
            },
        );
    }

    /// Writes the playlist file once the downloads have ended.
    fn save_playlist(&self, id: i32) {
        let settings = self.settings.borrow();
        if !settings.playlist_file {
            return;
        }
        if let Some((title, entries)) = library::playlist(id) {
            let (folder, name) = playlist::location(&title, &settings.pattern);
            let text = playlist::m3u(&title, folder.as_deref(), &entries);
            self.worker
                .save_playlist(settings.output_dir.clone(), folder, name, text);
        }
    }

    /// Warns once if the downloads will probably not fit. The size is only an
    /// estimate, so trying again starts them anyway.
    fn has_space(&self, app: &App, id: i32, only: Option<&[i32]>) -> bool {
        let needed = library::needed(id, only);
        let chosen = self.settings.borrow().output_dir.clone();
        let Some(free) = platform::free_space(chosen.as_deref()) else {
            return true;
        };
        if needed + SPARE_SPACE <= free || self.space_warned.replace(false) {
            return true;
        }
        self.space_warned.set(true);
        app.set_message(
            format!(
                "Not enough space: {} needed, {} free. Download again to start anyway.",
                library::size_text(Some(needed)),
                library::size_text(Some(free)).trim_start_matches("≈ "),
            )
            .into(),
        );
        false
    }

    fn open_folder(&self, app: &App, id: i32) {
        let Some(folder) = library::folder(id) else {
            return;
        };
        let chosen = self.settings.borrow().output_dir.clone();
        let folder = Some(folder.as_str()).filter(|folder| !folder.is_empty());
        if let Err(e) = platform::open_folder(chosen.as_deref(), folder) {
            app.set_message(format!("Could not open the folder: {e}").into());
        }
    }

    fn finished(&self) {
        if self.stopped.get() || !self.settings.borrow().notify {
            return;
        }
        if let Some(app) = self.app.upgrade() {
            let summary = app.get_summary();
            look::play(match summary.as_str() {
                "Downloaded" => Feel::Done,
                _ => Feel::Fail,
            });
            platform::notify(match summary.as_str() {
                "Downloaded" => "All downloads are finished",
                summary => summary,
            });
        }
    }

    fn download(&self, app: &App, tracks: Vec<i32>) {
        let with_job = |id| {
            Some(Queued {
                id,
                job: library::job(id)?,
                known: library::known(id),
            })
        };
        let tracks: Vec<_> = tracks.into_iter().filter_map(with_job).collect();
        if tracks.is_empty() {
            return;
        }
        app.set_message(Default::default());
        self.stopped.set(false);
        let settings = self.settings.borrow();
        self.worker.download(Downloads {
            tracks,
            output_dir: settings.output_dir.clone(),
            options: Options {
                format: settings.format,
                quality: settings.quality,
                write_tags: settings.write_tags,
                pace: settings.pace.then_some(settings.pace_seconds),
                existing: settings
                    .skip_existing
                    .then(|| lookup(settings.output_dir.clone())),
                lyrics: settings.lyrics,
                pattern: settings.pattern.clone(),
            },
            cancel: self.token(),
            wifi_only: settings.wifi_only,
        });
    }
}

fn preferences(settings: &Settings) -> playback::Preferences {
    let streaming = |kbps| spotiplayer_player::Streaming {
        kbps,
        normalise: settings.normalise,
    };
    playback::Preferences {
        output_dir: settings.output_dir.clone(),
        streaming: streaming(settings.wifi_kbps),
        mobile: streaming(settings.mobile_kbps),
    }
}

fn lookup(chosen: Option<PathBuf>) -> Lookup {
    Arc::new(move |folder, base, ext, duration_ms| {
        platform::find_existing(chosen.as_deref(), folder, base, ext, duration_ms)
    })
}

fn pattern_hint(pattern: &str) -> String {
    match naming::example(pattern) {
        Ok(example) => format!("Example: {example}"),
        Err(problem) => problem.to_string(),
    }
}

/// Shared texts have words around the link, which are left out.
fn links_in(text: &str) -> Vec<String> {
    text.split_whitespace()
        // Several apps put quotes or brackets around it.
        .map(|word| word.trim_matches(['"', '<', '>', '(', ')', ',']))
        .filter(|word| is_spotify_link(word))
        .map(str::to_string)
        .collect()
}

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
    connect_callbacks(&app, &controller);
    {
        controller.pass_preferences();
        wishes::connect(&app, &controller);
        recap::connect(&app, &controller);
        studio::connect(&app, &controller);
        visualizer::connect(&app, &controller);
        mini::connect(&app);
        menu::connect(&app, &controller);
        account::restore();
        drama::restore();
        drama::connect(&app);
        pages::connect(&app, &controller);
        mix::connect(&app, &controller);
        connect_sound(&app, &controller);
        look::connect(&app, &controller);
        backup::connect(&app, &controller);
        playback::start(&app, &controller);
        #[cfg(target_os = "android")]
        {
            let c = controller.clone();
            platform::on_wanted(move |what| {
                if let Some(app) = c.app.upgrade() {
                    if !widgets::wanted(&c, &app, &what) {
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

    app.run()?;
    controller.stop();
    library::save();
    {
        playback::save();
        let volume = app.global::<Playback>().get_volume();
        if volume != controller.settings.borrow().volume {
            controller.change_settings(|s| s.volume = volume);
        }
    }
    Ok(())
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
}

fn connect_callbacks(app: &App, controller: &Rc<Controller>) {
    // Hands each callback the controller and the (still existing) app.
    macro_rules! on {
        ($setter:ident, |$c:ident, $app:ident $(, $arg:ident)*| $body:expr) => {{
            let $c = controller.clone();
            app.$setter(move |$($arg),*| {
                let Some($app) = $c.app.upgrade() else { return };
                let _ = &$app;
                $body;
            });
        }};
    }

    on!(on_add_links, |c, app, text| c.add_links(&app, &text));
    on!(on_open_collection, |c, app, id| c.open(&app, id));
    on!(on_download_all, |c, app, id| c
        .download_from(&app, id, None));
    on!(on_check_new, |c, app| c.check_new(&app));
    on!(on_retry_failed, |c, app, id| {
        // Ids start at 1.
        for (id, tracks) in library::failed((id > 0).then_some(id)) {
            c.download_from(&app, id, Some(&tracks));
        }
    });
    on!(on_rows_shown, |c, app, first, last| {
        let id = app.get_open().id;
        library::set_visible(&app, id, first.max(0) as usize, last.max(0) as usize)
    });
    {
        on!(on_selecting_changed, |c, app, id, on| {
            library::set_selecting(&app, id, on)
        });
        on!(on_toggle_selected, |c, app, id| {
            library::toggle_selected(&app, id)
        });
        on!(on_select_all, |c, app, id| library::select_all(&app, id));
        on!(on_download_selected, |c, app, id| {
            let tracks = library::selected(id);
            if !tracks.is_empty() && c.has_space(&app, id, Some(&tracks)) {
                library::set_selecting(&app, id, false);
                let tracks = library::enqueue(&app, id, Some(&tracks));
                c.download(&app, tracks)
            }
        });
        app.on_matches(|id, text| library::matches(id, &text));
        on!(on_account_changed, |c, app| if app.get_signed_in() {
            c.check_followed(&app);
            pages::signed_in(&c, &app)
        } else {
            account::forget();
            boards::forget(&app);
            playback::forget_devices(&app);
            jam::forget(&app);
            pages::library_changed(&app)
        });
    }
    on!(on_download_track, |c, app, id| {
        let tracks = library::enqueue_track(&app, id);
        c.download(&app, tracks)
    });
    on!(on_stop, |c, app| c.stop());
    on!(on_login, |c, app| c.worker.login(c.token()));
    on!(on_logout, |c, app| c.worker.logout());
    on!(on_format_selected, |c, app, index| {
        c.change_settings(|s| s.format = FORMATS[index as usize])
    });
    on!(on_quality_selected, |c, app, index| {
        c.change_settings(|s| s.quality = QUALITIES[index as usize])
    });
    on!(on_write_tags_toggled, |c, app| {
        c.change_settings(|s| s.write_tags = !s.write_tags)
    });
    on!(on_pause_selected, |c, app, index| {
        c.change_settings(|s| {
            // The first choice is none.
            let pace = (index as usize).checked_sub(1).map(|index| PACES[index]);
            s.pace = pace.is_some();
            s.pace_seconds = pace.unwrap_or(s.pace_seconds);
        })
    });
    on!(on_skip_existing_toggled, |c, app| {
        c.change_settings(|s| s.skip_existing = !s.skip_existing)
    });
    on!(on_playlist_file_toggled, |c, app| {
        c.change_settings(|s| s.playlist_file = !s.playlist_file)
    });
    on!(on_lyrics_toggled, |c, app| {
        c.change_settings(|s| s.lyrics = !s.lyrics)
    });
    on!(on_notify_toggled, |c, app| {
        c.change_settings(|s| s.notify = !s.notify)
    });
    on!(on_wifi_only_toggled, |c, app| {
        c.change_settings(|s| s.wifi_only = !s.wifi_only)
    });
    on!(on_pattern_edited, |c, app, text| {
        // While it is not usable, keep the old one.
        if naming::check_pattern(&text).is_ok() {
            c.change_settings(|s| s.pattern = text.as_str().into());
        }
        app.set_pattern_hint(pattern_hint(&text).into())
    });
    {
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
    on!(on_limit_edited, |c, app, text| {
        c.change_settings(|s| s.limit = text.trim().parse().unwrap_or(0))
    });
    on!(on_output_edited, |c, app, text| {
        let text = text.trim();
        // While the field is empty, keep the old folder.
        if !text.is_empty() {
            c.change_settings(|s| s.output_dir = Some(text.into()));
        }
    });
    on!(on_choose_folder, |c, app| {
        let chosen = c.settings.borrow().output_dir.clone();
        let c = c.clone();
        platform::choose_folder(chosen.as_deref(), move |folder| {
            c.change_settings(|s| s.output_dir = Some(folder))
        });
    });
}

/// Keeps the system informed about work that must survive in the background.
fn update_work(app: &App) {
    thread_local! {
        static LAST: RefCell<Option<String>> = const { RefCell::new(None) };
    }
    let work = if app.get_signing_in() {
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

#[cfg(test)]
mod tests {
    #[test]
    fn splits_links() {
        let (a, b) = ("spotify:track:1", "https://spotify.link/x");
        let text = format!(" {a}\n\nListen to this: {b}\r\n");
        assert_eq!(super::links_in(&text), [a, b]);
        assert!(super::links_in(" \n").is_empty());
    }
}
