//! Runs sign-in, lookups and downloads off the UI thread.

mod covers;
mod downloads;
mod lists;
mod profile;
mod text;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use slint::Image;
use spotiplayer_core::auth::{Auth, Prompt};
use spotiplayer_core::{
    connect, pace_delay, AudioCache, CancellationToken, Client, Error, Job, Result,
};
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use crate::artwork::Artwork;
use crate::library::CoverOf;
use crate::source::Source;
use crate::{artwork, cache, library, platform, update_work, App, Track, TrackState};

pub use covers::{any_cover_file, cover_file};
pub use downloads::{Downloads, Queued};
pub use profile::show_saved_profile;
pub use text::duration;

use covers::{covers_dir, load_artwork};
use lists::RESOLVE_TIMEOUT;
use profile::{device_id, forget_profile, update_profile};
use text::explain;

const ROW_COVER: u32 = 112;

const PAGE_COVER: u32 = 464;

const PLAYER_COVER: u32 = 640;

type Connector = Box<
    dyn Fn() -> std::pin::Pin<Box<dyn Future<Output = std::result::Result<Client, String>> + Send>>
        + Send
        + Sync,
>;

/// For covers outside of the library, such as of what played last.
const SPARE_COVERS: u64 = 200 * 1024 * 1024;

const MAX_LOG_CHARS: usize = 20_000;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct Ui(slint::Weak<App>);

impl Ui {
    fn run(&self, change: impl FnOnce(&App) + Send + 'static) {
        // Fails only while the app is closing.
        let _ = self.0.upgrade_in_event_loop(move |app| change(&app));
    }

    fn track(&self, id: i32, change: impl FnOnce(&mut Track) + Send + 'static) {
        self.run(move |app| library::update_track(app, id, change));
    }

    fn log(&self, line: String) {
        log::info!("{line}");
        self.run(move |app| append_log(app, &line));
    }

    fn show_error(&self, error: &Error) {
        let text = explain(error);
        self.run(move |app| app.set_message(text.into()));
    }

    fn fail(&self, id: i32, error: &Error) {
        self.log(format!("Failed: {error}"));
        let (state, detail) = match error {
            Error::Cancelled => (TrackState::Cancelled, "Stopped".to_string()),
            _ => (TrackState::Failed, explain(error)),
        };
        self.track(id, move |track| {
            track.state = state;
            track.detail = detail.into();
        });
    }
}

pub fn append_log(app: &App, line: &str) {
    let log = format!("{}{line}\n", app.get_log());
    let excess = log.chars().count().saturating_sub(MAX_LOG_CHARS);
    let log: String = log.chars().skip(excess).collect();
    app.set_log(log.into());
}

pub struct Worker {
    /// Only `None` while dropping.
    runtime: Option<Runtime>,
    shared: Arc<Shared>,
    downloads: UnboundedSender<Downloads>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Cancelled downloads get a moment to remove their temporary files,
        // but a stalled connection must not keep the app from closing.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_secs(2));
        }
    }
}

/// State shared by the background tasks.
struct Shared {
    ui: Ui,
    auth: Arc<Auth>,
    /// Locked while connecting, so there is only one sign-in at a time.
    client: tokio::sync::Mutex<Option<Client>>,
    /// Sign in again on the next connection, even with a valid token.
    next_track: AtomicI32,
    /// Collections whose details are being loaded.
    loading: Mutex<HashSet<i32>>,
    /// Tracks in a row Spotify sent no key for.
    refused: AtomicU32,
    /// Spotify wants no more, so the rest of the downloads is left out.
    halted: AtomicBool,
    /// The user does not want to sign in to Spotify.
    without_spotify: AtomicBool,
    /// The files of this run by the address of their song.
    fetched: Mutex<HashMap<String, String>>,
    /// Of songs from YouTube Music, for their files.
    covers: spotiplayer_core::download::CoverCache,
    /// Space for streamed music.
    cache_bytes: AtomicU64,
}

impl Worker {
    /// `next_track` is the first unused id for tracks.
    pub fn new(app: slint::Weak<App>, auth: Auth, next_track: i32) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            // Little happens at the same time, and every thread costs memory.
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("cannot start the async runtime");
        let shared = Arc::new(Shared {
            ui: Ui(app),
            auth: Arc::new(auth),
            client: Default::default(),
            next_track: AtomicI32::new(next_track),
            loading: Default::default(),
            refused: AtomicU32::new(0),
            fetched: Mutex::default(),
            halted: AtomicBool::new(false),
            without_spotify: AtomicBool::new(false),
            covers: Default::default(),
            cache_bytes: AtomicU64::new(0),
        });

        // Downloads run one after the other, whatever else is going on.
        let (downloads, mut queue) = unbounded_channel::<Downloads>();
        let worker = shared.clone();
        runtime.spawn(async move {
            while let Some(batch) = queue.recv().await {
                let batch = Arc::new(batch);
                let mut pause = false;
                worker.refused.store(0, Ordering::Relaxed);
                worker.halted.store(false, Ordering::Relaxed);
                for track in batch.tracks.clone() {
                    let id = track.id;
                    if pause && !worker.halted.load(Ordering::Relaxed) {
                        // A pause between tracks keeps Spotify from
                        // rate-limiting us. A cancel cuts it short; the
                        // remaining tracks are then marked as stopped below.
                        if let Some(pace) = batch.options.pace {
                            tokio::select! {
                                _ = tokio::time::sleep(pace_delay(pace)) => {},
                                () = batch.cancel.cancelled() => {}
                            }
                        }
                    }
                    let (task, batch) = (worker.clone(), batch.clone());
                    let done = guarded(async move { Ok(task.download(track, &batch).await) });
                    pause = done.await.unwrap_or_else(|e| {
                        worker.report(&e);
                        worker.ui.fail(id, &e);
                        true
                    });
                }
            }
        });
        Self {
            runtime: Some(runtime),
            shared,
            downloads,
        }
    }

    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        if let Some(runtime) = &self.runtime {
            runtime.spawn(task);
        }
    }

    pub fn set_without_spotify(&self, on: bool) {
        self.shared.without_spotify.store(on, Ordering::Relaxed);
    }

    /// Applies to the next connection.
    pub fn set_cache(&self, megabytes: u32) {
        let bytes = u64::from(megabytes) * 1024 * 1024;
        self.shared.cache_bytes.store(bytes, Ordering::Relaxed);
    }

    pub fn start_player(&self, hooks: spotiplayer_player::Hooks) -> spotiplayer_player::Engine {
        let runtime = self.runtime.as_ref().expect("only gone while dropping");
        spotiplayer_player::Engine::start(runtime.handle(), hooks)
    }

    /// Connects for the player.
    pub fn connector(&self) -> Connector {
        let shared = self.shared.clone();
        Box::new(move || {
            let shared = shared.clone();
            Box::pin(async move {
                let connected = shared.client(&CancellationToken::new()).await;
                connected.map_err(|e| explain(&e))
            })
        })
    }

    pub fn handle(&self) -> Handle {
        let runtime = self.runtime.as_ref().expect("only gone while dropping");
        Handle {
            shared: self.shared.clone(),
            runtime: runtime.handle().clone(),
        }
    }

    pub fn ask<T: Send + 'static, F: crate::source::Request<T>>(
        &self,
        request: impl FnOnce(Source) -> F + Send + 'static,
        done: impl FnOnce(&App, std::result::Result<T, String>) + Send + 'static,
    ) {
        self.handle().ask(request, done);
    }

    /// Like [`Self::ask`], but first gives the answer of the last time, if
    /// there is one. If that is younger than `fresh`, Spotify is not asked.
    /// Otherwise `done` runs again if the answer is another one now.
    pub fn ask_kept<T, F>(
        &self,
        key: String,
        fresh: Duration,
        request: impl FnOnce(Source) -> F + Send + 'static,
        done: impl Fn(&App, std::result::Result<T, String>) + Clone + Send + 'static,
    ) where
        T: serde::Serialize + serde::de::DeserializeOwned + Send + 'static,
        F: crate::source::Request<T>,
    {
        let shared = self.shared.clone();
        self.spawn(async move {
            let asked = key.clone();
            let kept = tokio::task::spawn_blocking(move || cache::get::<T>(&asked)).await;
            let kept = kept.ok().flatten();
            let known = kept.is_some();
            if let Some((value, age)) = kept {
                let done = done.clone();
                shared.ui.run(move |app| done(app, Ok(value)));
                if age < fresh {
                    return;
                }
            }
            let task = shared.clone();
            let answer = guarded(async move {
                let source = task.source(&CancellationToken::new()).await?;
                within(RESOLVE_TIMEOUT, request(source)).await
            });
            let answer = match answer.await {
                Ok(value) => {
                    let keep = move || (cache::put(&key, &value), value);
                    match tokio::task::spawn_blocking(keep).await {
                        Ok((false, _)) if known => return,
                        Ok((_, value)) => Ok(value),
                        Err(_) => return,
                    }
                }
                Err(e) => {
                    log::warn!("request failed: {e}");
                    if known {
                        return;
                    }
                    Err(explain(&e))
                }
            };
            shared.ui.run(move |app| done(app, answer));
        });
    }

    /// Gets the covers of the next tracks ready.
    pub fn prepare_covers(&self, urls: Vec<String>) {
        let ui = self.shared.ui.clone();
        self.spawn(async move {
            for url in urls {
                let file = artwork::cached(&covers_dir(), &url, PLAYER_COVER);
                if let Some(art) = load_artwork(Some(url.clone()), PLAYER_COVER).await {
                    ui.run(move |_| crate::playback::cover_ready(url, art, file));
                }
            }
        });
    }

    /// Ids for new tracks; returns the first.
    pub fn reserve(&self, tracks: usize) -> i32 {
        let next = &self.shared.next_track;
        next.fetch_add(tracks as i32, Ordering::Relaxed)
    }

    /// Loads the large cover of the track that plays.
    pub fn load_player_cover(&self, url: String) {
        let ui = self.shared.ui.clone();
        self.spawn(async move {
            let file = artwork::cached(&covers_dir(), &url, PLAYER_COVER);
            if let Some(art) = load_artwork(Some(url.clone()), PLAYER_COVER).await {
                ui.run(move |app| crate::playback::show_cover(app, &url, art, file));
            }
        });
    }

    /// Loads a cover for whatever wants it.
    pub fn load_cover(&self, url: String, show: impl FnOnce(&App, Image) + Send + 'static) {
        let ui = self.shared.ui.clone();
        self.spawn(async move {
            if let Some(art) = load_artwork(Some(url), PAGE_COVER).await {
                ui.run(move |app| show(app, Image::from_rgb8(art.pixels)));
            }
        });
    }

    pub fn login(&self, cancel: CancellationToken) {
        let shared = self.shared.clone();
        self.spawn(async move {
            let task = shared.clone();
            let done = guarded(async move { task.client(&cancel).await.map(drop) });
            if let Err(e) = done.await {
                shared.report(&e);
            }
        });
    }

    pub fn logout(&self) {
        let shared = self.shared.clone();
        self.spawn(async move {
            *shared.client.lock().await = None;
            match shared.auth.sign_out() {
                Ok(()) => {
                    forget_profile();
                    cache::clear();
                    shared.ui.run(|app| {
                        app.set_signed_in(false);
                        show_saved_profile(app);
                    });
                }
                Err(e) => shared.report(&e),
            }
        });
    }

    /// Looks up a link and fills in the collection `id`.
    pub fn open(&self, id: i32, link: String, limit: usize, cancel: CancellationToken) {
        let shared = self.shared.clone();
        self.spawn(async move {
            let task = shared.clone();
            let done = guarded(async move { task.open(id, &link, limit, &cancel).await });
            if let Err(e) = done.await {
                shared.report(&e);
                let info = match e {
                    Error::Cancelled => "Stopped".to_string(),
                    _ => explain(&e),
                };
                shared.ui.run(move |app| {
                    library::update(app, id, |collection| {
                        collection.loading = false;
                        collection.failed = true;
                        collection.info = info.into();
                    });
                    library::refresh(app);
                });
            }
        });
    }

    /// Loads the covers of a restored library, from the last time if possible.
    pub fn load_covers(&self, covers: Vec<(CoverOf, String)>) {
        let ui = self.shared.ui.clone();
        self.spawn(async move {
            let size = |of: &CoverOf| match of {
                CoverOf::Collection(_) => PAGE_COVER,
                CoverOf::Track(_) => ROW_COVER,
            };
            let wanted: Vec<_> = covers.iter().map(|(o, u)| (u.clone(), size(o))).collect();
            let tidy = move || {
                cache::tidy();
                artwork::tidy(&covers_dir(), &wanted, SPARE_COVERS)
            };
            let _ = tokio::task::spawn_blocking(tidy).await;
            for (of, url) in covers {
                // Those of tracks follow when they are on screen.
                let CoverOf::Collection(id) = of else {
                    continue;
                };
                if let Some(art) = load_artwork(Some(url), PAGE_COVER).await {
                    ui.run(move |app| {
                        library::update(app, id, |c| c.cover = Image::from_rgb8(art.pixels));
                    });
                }
            }
        });
    }

    /// Loads the covers of some tracks.
    pub fn load_track_covers(&self, covers: Vec<(i32, String)>) {
        let ui = self.shared.ui.clone();
        self.spawn(async move {
            // The tracks of an album share their cover.
            let mut last: (String, Option<Artwork>) = Default::default();
            for (id, url) in covers {
                if last.0 != url {
                    last = (url.clone(), load_artwork(Some(url), ROW_COVER).await);
                }
                let art = last.1.clone();
                ui.run(move |app| {
                    library::show_cover(app, id, art.map(|art| Image::from_rgb8(art.pixels)));
                });
            }
        });
    }

    /// Fills in the rows of a collection nothing is known about yet.
    pub fn load_details(&self, id: i32, jobs: Vec<(i32, Job)>, cancel: CancellationToken) {
        let shared = self.shared.clone();
        self.spawn(async move {
            if let Err(e) = shared.load_details(id, jobs, &cancel).await {
                log::warn!("no details for collection {id}: {e}");
            }
        });
    }

    /// Looks for new tracks in the collections, given with their address.
    pub fn update(&self, lists: Vec<(i32, String)>, limit: usize, cancel: CancellationToken) {
        let shared = self.shared.clone();
        self.spawn(async move {
            let (mut found, mut problem) = (0, None);
            for (id, uri) in lists {
                match shared.update(id, &uri, limit, &cancel).await {
                    Ok(new) => found += new,
                    Err(e) => {
                        shared.ui.log(format!("Could not check {uri}: {e}"));
                        let stop = e.is_rate_limit()
                            || matches!(e, Error::Cancelled | Error::PremiumRequired(_));
                        problem = Some(e);
                        if stop {
                            break;
                        }
                    }
                }
            }
            if let Some(e) = &problem {
                shared.report(e);
            }
            let notice = match (found, &problem) {
                (0, Some(_)) => String::new(),
                (0, None) => "No new tracks".to_string(),
                (1, _) => "1 new track".to_string(),
                (n, _) => format!("{n} new tracks"),
            };
            shared.ui.run(move |app| {
                app.set_checking(false);
                app.set_notice(notice.into());
            });
        });
    }

    /// Like [`Self::update`], but nobody asked, so nobody is told.
    pub fn update_followed(
        &self,
        lists: Vec<(i32, String)>,
        limit: usize,
        cancel: CancellationToken,
    ) {
        let shared = self.shared.clone();
        self.spawn(async move {
            for (id, uri) in lists {
                if let Err(e) = shared.update(id, &uri, limit, &cancel).await {
                    log::warn!("cannot look for new songs in {uri}: {e}");
                    // The rest would hardly go better.
                    return;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }

    /// Writes a playlist file into `folder` below the download folder.
    pub fn save_playlist(
        &self,
        chosen: Option<PathBuf>,
        folder: Option<String>,
        name: String,
        text: String,
    ) {
        let ui = self.shared.ui.clone();
        self.spawn(async move {
            let write = tokio::task::spawn_blocking(move || {
                platform::save_playlist(chosen.as_deref(), folder.as_deref(), &name, &text)
            });
            if let Ok(Err(e)) = write.await {
                ui.log(format!("  warning: could not save the playlist file: {e}"));
            }
        });
    }

    pub fn download(&self, downloads: Downloads) {
        let _ = self.downloads.send(downloads);
    }
}

/// Starts requests from anywhere, such as from the answer to another one.
#[derive(Clone)]
pub struct Handle {
    shared: Arc<Shared>,
    runtime: tokio::runtime::Handle,
}

impl Handle {
    /// Works on another thread and gives the result to the UI.
    pub fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&App, T) + Send + 'static,
    ) {
        let ui = self.shared.ui.clone();
        self.runtime.spawn_blocking(move || {
            let result = work();
            ui.run(move |app| done(app, result));
        });
    }

    /// On the UI thread.
    pub fn run(&self, act: impl FnOnce(&App) + Send + 'static) {
        self.shared.ui.run(act);
    }

    pub fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        self.runtime.spawn(task);
    }

    pub fn show(&self, show: impl FnOnce(&App) + Send + 'static) {
        self.shared.ui.run(show);
    }

    /// The connection, but without asking the user to sign in.
    pub async fn client(&self) -> std::result::Result<Client, String> {
        if !self.shared.auth.is_signed_in() {
            return Err("not signed in".into());
        }
        let connected = self.shared.client(&CancellationToken::new()).await;
        connected.map_err(|e| explain(&e))
    }

    pub async fn disconnect(&self) {
        *self.shared.client.lock().await = None;
    }

    /// Asks Spotify for something and passes the answer on to the window.
    pub fn ask<T: Send + 'static, F: crate::source::Request<T>>(
        &self,
        request: impl FnOnce(Source) -> F + Send + 'static,
        done: impl FnOnce(&App, std::result::Result<T, String>) + Send + 'static,
    ) {
        let shared = self.shared.clone();
        self.runtime.spawn(async move {
            let task = shared.clone();
            let answer = guarded(async move {
                let source = task.source(&CancellationToken::new()).await?;
                within(RESOLVE_TIMEOUT, request(source)).await
            });
            let answer = answer.await.map_err(|e| {
                log::warn!("request failed: {e}");
                explain(&e)
            });
            shared.ui.run(move |app| done(app, answer));
        });
    }

    /// Loads a cover for a list.
    pub fn load_image(
        &self,
        url: String,
        size: u32,
        done: impl FnOnce(&App, Option<Artwork>) + Send + 'static,
    ) {
        let ui = self.shared.ui.clone();
        self.runtime.spawn(async move {
            let art = load_artwork(Some(url), size).await;
            ui.run(move |app| done(app, art));
        });
    }

    pub fn load_details(&self, id: i32, jobs: Vec<(i32, Job)>) {
        let shared = self.shared.clone();
        self.runtime.spawn(async move {
            let cancel = CancellationToken::new();
            if let Err(e) = shared.load_details(id, jobs, &cancel).await {
                log::warn!("no details for collection {id}: {e}");
            }
        });
    }

    /// Looks at a list again that has changed.
    pub fn update_quietly(&self, id: i32, uri: String) {
        let shared = self.shared.clone();
        self.runtime.spawn(async move {
            let cancel = CancellationToken::new();
            if let Err(e) = shared.update(id, &uri, usize::MAX, &cancel).await {
                log::warn!("cannot update {uri}: {e}");
            }
        });
    }

    /// Runs something later, also while the window is not there.
    pub fn after(&self, time: Duration, then: impl FnOnce() + Send + 'static) -> CancellationToken {
        let cancel = CancellationToken::new();
        let cancelled = cancel.clone();
        self.runtime.spawn(async move {
            tokio::select! {
                () = cancelled.cancelled() => {}
                () = tokio::time::sleep(time) => then(),
            }
        });
        cancel
    }
}

/// Turns a panic into an error. It would otherwise go unnoticed and leave the
/// UI waiting forever.
async fn guarded<T: Send + 'static>(
    task: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    tokio::spawn(task).await.unwrap_or_else(|e| {
        log::error!("background task failed: {e}");
        Err(Error::Other("Internal error, please try again".into()))
    })
}

/// librespot waits forever for some answers.
async fn in_time<T>(request: impl Future<Output = Result<T>>) -> Result<T> {
    within(REQUEST_TIMEOUT, request).await
}

async fn within<T>(limit: Duration, request: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(limit, request)
        .await
        .unwrap_or_else(|_| {
            Err(Error::Other(
                "Spotify did not answer, please try again".into(),
            ))
        })
}

impl Shared {
    fn report(&self, error: &Error) {
        if !matches!(error, Error::Cancelled) {
            self.ui.log(format!("Error: {error}"));
            self.ui.show_error(error);
        }
    }

    /// Returns the connected client, signing in and connecting if necessary.
    async fn client(&self, cancel: &CancellationToken) -> Result<Client> {
        let mut current = self.client.lock().await;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(client) = current.as_ref().filter(|c| c.is_connected()) {
            return Ok(client.clone());
        }

        let auth = self.auth.clone();
        let ui = self.ui.clone();
        let login_cancel = cancel.clone();
        let token = tokio::task::spawn_blocking(move || {
            auth.access_token(false, &login_cancel, &|prompt| match prompt {
                Prompt::OpenUrl(url) => {
                    ui.run(|app| {
                        app.set_signing_in(true);
                        update_work(app);
                    });
                    if let Err(e) = platform::open_url(url) {
                        ui.log(format!("Could not open a browser: {e}"));
                        // The address holds no secrets, only a challenge.
                        ui.log(format!("Open this address to sign in: {url}"));
                        ui.show_error(&Error::SignIn(
                            "Could not open your browser. Copy the address from the log.".into(),
                        ));
                    }
                }
                Prompt::Waiting(_) => {}
                Prompt::Warning(message) => ui.log(message),
            })
        })
        .await
        .unwrap_or_else(|e| Err(Error::Other(e.to_string())));
        let signed_in = self.auth.is_signed_in();
        self.ui.run(move |app| {
            app.set_signing_in(false);
            app.set_signed_in(signed_in);
            update_work(app);
        });

        let token = token?;
        let bytes = self.cache_bytes.load(Ordering::Relaxed);
        let cache = (bytes > 0).then(|| AudioCache {
            folder: platform::cache_dir(),
            bytes,
        });
        let client = tokio::select! {
            () = cancel.cancelled() => Err(Error::Cancelled),
            client = in_time(connect(&token, cache, device_id())) => client,
        }?;
        self.ui.log("Connected to Spotify".into());
        *current = Some(client.clone());
        tokio::spawn(update_profile(self.ui.clone(), client.clone()));
        Ok(client)
    }

    /// Connects, unless the music is made up.
    async fn source(&self, cancel: &CancellationToken) -> Result<Source> {
        if crate::demo::active() {
            return Ok(Source::Demo);
        }
        if self.without_spotify.load(Ordering::Relaxed) && !self.auth.is_signed_in() {
            return Ok(Source::YouTube);
        }
        self.client(cancel).await.map(Source::Spotify)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panics_become_errors() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let result: Result<()> = runtime.block_on(guarded(async { panic!("test") }));
        assert!(matches!(result, Err(Error::Other(_))));
    }
}
