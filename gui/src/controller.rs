//! What everything on the UI thread shares, and how downloads are started.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use slint::{ComponentHandle, ModelRc};
use spotiplayer_core::settings::{Settings, PACES};
use spotiplayer_core::uri::{expand_short_link, is_short_link, is_spotify_link};
use spotiplayer_core::{playlist, shelf, youtube, CancellationToken, Lookup, Options};

use crate::callbacks::{pattern_hint, BITRATES, CACHES, CROSSFADES, FORMATS, PRESETS, QUALITIES};
use crate::worker::{Downloads, Queued, Worker};
use crate::{
    account, jam, library, local, look, pages, platform, playback, sharing, studio, together, App,
    Feel, Sound, YouTube,
};

/// Ties the window, the settings and the background work together.
pub struct Controller {
    pub app: slint::Weak<App>,
    pub settings: RefCell<Settings>,
    pub worker: Worker,
    /// Shared by everything started since the last stop.
    pub cancel: RefCell<CancellationToken>,
    pub next_id: Cell<i32>,
    /// The user stopped the downloads, so their end is no news.
    pub stopped: Cell<bool>,
    /// The user knows that the space may not suffice.
    pub space_warned: Cell<bool>,
    pub preferences: playback::SharedPreferences,
}

/// Kept free for the system and the temporary copies.
const SPARE_SPACE: u64 = 100 * 1024 * 1024;

impl Controller {
    pub fn token(&self) -> CancellationToken {
        self.cancel.borrow().clone()
    }

    pub fn stop(&self) {
        self.stopped.set(true);
        self.cancel.replace(CancellationToken::new()).cancel();
    }

    pub fn change_settings(&self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings.borrow_mut());
        self.pass_preferences();
        self.show_settings();
        crate::cloud::changed("settings.json");
        if let Err(e) = self.settings.borrow().save(&platform::settings_path()) {
            if let Some(app) = self.app.upgrade() {
                app.set_message(format!("Could not save the settings: {e}").into());
            }
        }
    }

    /// Tells the player about the settings.
    pub fn pass_preferences(&self) {
        let settings = self.settings.borrow();
        *self.preferences.lock().unwrap_or_else(|e| e.into_inner()) = preferences(&settings);
        self.worker.set_cache(settings.cache_mb);
        local::set_folder(settings.local_dir.as_deref());
        playback::set_sound(settings.crossfade, settings.equalizer);
        together::set_lag(settings.lag_ms);
        if let Some(app) = self.app.upgrade() {
            studio::pass(&app, &settings.studio);
        }
    }

    pub fn show_settings(&self) {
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
            let local = settings.local_dir.as_deref();
            let local = local.map(|dir| platform::folder_label(Some(dir)));
            sound.set_local_folder(local.unwrap_or_default().into());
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

    pub fn limit(&self) -> usize {
        match self.settings.borrow().limit {
            0 => usize::MAX,
            limit => limit,
        }
    }

    pub fn new_id(&self) -> i32 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        id
    }

    pub fn download_track(&self, app: &App, id: i32) {
        let tracks = library::enqueue_track(app, id);
        self.download(app, tracks);
    }

    /// Shows a collection and loads what is not known about it yet.
    pub fn open(&self, app: &App, id: i32) {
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
    pub fn check_new(self: &Rc<Self>, app: &App) {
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
    pub fn toggle_follow(&self, app: &App, id: i32) {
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
    pub fn check_followed(&self, app: &App) {
        const PAUSE: i64 = 12 * 60 * 60;
        let lists = library::followed();
        if app.get_signed_in() && !lists.is_empty() && account::is_due(PAUSE) {
            self.worker
                .update_followed(lists, self.limit(), self.token());
        }
    }

    /// Downloads the given tracks of a collection, or all that are left.
    pub fn download_from(&self, app: &App, id: i32, only: Option<&[i32]>) {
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

    /// Downloads this without showing it. Returns the collection it is in.
    pub fn download_link(self: &Rc<Self>, app: &App, link: &str) -> i32 {
        let id = self.new_id();
        library::add(app, id, link);
        self.worker
            .open(id, link.into(), self.limit(), self.token());
        let c = self.clone();
        library::when_ready(app, id, move |app| c.download_from(app, id, None));
        id
    }

    /// Looks up the links; `start` also downloads them.
    pub fn add_links(self: &Rc<Self>, app: &App, text: &str) {
        if app.global::<YouTube>().get_alone() {
            let mut words = text.split_whitespace();
            if let Some(uri) = words.find_map(youtube::address_in) {
                return pages::open_uri(self, app, &uri, "");
            }
            let here = |uri: &str| youtube::is(uri) || shelf::is_own(uri);
            if !here(text.trim()) {
                let message = format!("This is not a YouTube link: {}", text.trim());
                return app.set_message(message.into());
            }
        }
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
    pub fn open_short_link(&self, link: String) {
        self.worker.handle().blocking(
            move || expand_short_link(&link).map_err(|e| e.to_string()),
            move |app, target| match target {
                Ok(target) => playback::with_controller(|c| c.add_links(app, &target)),
                Err(e) => app.set_message(e.into()),
            },
        );
    }

    /// Writes the playlist file once the downloads have ended.
    pub fn save_playlist(&self, id: i32) {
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
    pub fn has_space(&self, app: &App, id: i32, only: Option<&[i32]>) -> bool {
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

    pub fn open_folder(&self, app: &App, id: i32) {
        let Some(folder) = library::folder(id) else {
            return;
        };
        let chosen = self.settings.borrow().output_dir.clone();
        let folder = Some(folder.as_str()).filter(|folder| !folder.is_empty());
        if let Err(e) = platform::open_folder(chosen.as_deref(), folder) {
            app.set_message(format!("Could not open the folder: {e}").into());
        }
    }

    pub fn finished(&self) {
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

    pub fn download(&self, app: &App, tracks: Vec<i32>) {
        let with_job = |id| {
            let job = library::job(id)?;
            Some(Queued {
                id,
                file: library::file(&job.uri.to_uri()),
                job,
                known: library::known(id),
            })
        };
        let tracks: Vec<_> = tracks.into_iter().filter_map(with_job).collect();
        if tracks.is_empty() {
            return;
        }
        crate::usage::used("downloads");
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

pub fn preferences(settings: &Settings) -> playback::Preferences {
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

/// Shared texts have words around the link, which are left out.
fn links_in(text: &str) -> Vec<String> {
    text.split_whitespace()
        // Several apps put quotes or brackets around it.
        .map(|word| word.trim_matches(['"', '<', '>', '(', ')', ',']))
        .filter(|word| is_spotify_link(word))
        .map(str::to_string)
        .collect()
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
