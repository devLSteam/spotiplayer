//! Runs sign-in, lookups and downloads off the UI thread.

use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use slint::Image;
use spotidownloader_core::auth::{Auth, Prompt};
use spotidownloader_core::{
    connect, online, pace_delay, AudioCache, CancellationToken, Client, Collection, Error, Event,
    EventSink, Job, Known, Offer, Options, Result, Saved,
};
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use crate::artwork::{self, Artwork};
use crate::library::CoverOf;
use crate::source::Source;
use crate::{cache, store::SavedCollection};
use crate::{library, platform, update_work, App, Track, TrackState};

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
/// Between two requests for the details of many tracks.
const DETAILS_PAUSE: Duration = Duration::from_millis(250);
/// Twice the size on screen, for dense displays.
const PROFILE_PICTURE: u32 = 64;
const WIFI_CHECK: Duration = Duration::from_secs(3);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Looking up an artist takes many requests.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(180);
/// How often to look whether the connection is back.
const ONLINE_CHECK: Duration = Duration::from_secs(5);
/// How long to wait each time Spotify asks for fewer requests, in minutes.
/// After the last one the downloads end.
const BREAKS: [u64; 3] = [2, 5, 15];
/// After as many tracks in a row without a key, Spotify has had enough.
const MAX_REFUSED: u32 = 3;
/// Further tries for a track after the session with Spotify broke.
const MAX_RECONNECTS: u32 = 2;

pub struct Downloads {
    pub tracks: Vec<Queued>,
    /// As chosen in the settings; `None` is the platform's default.
    pub output_dir: Option<PathBuf>,
    pub options: Options,
    pub cancel: CancellationToken,
    /// Wait while there is no Wi-Fi.
    pub wifi_only: bool,
}

#[derive(Clone)]
pub struct Queued {
    pub id: i32,
    pub job: Job,
    /// Enough to look for an earlier download, if there is any.
    pub known: Option<(Known, Offer)>,
}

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
            halted: AtomicBool::new(false),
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

    /// Applies to the next connection.
    pub fn set_cache(&self, megabytes: u32) {
        let bytes = u64::from(megabytes) * 1024 * 1024;
        self.shared.cache_bytes.store(bytes, Ordering::Relaxed);
    }

    pub fn start_player(
        &self,
        hooks: spotidownloader_player::Hooks,
    ) -> spotidownloader_player::Engine {
        let runtime = self.runtime.as_ref().expect("only gone while dropping");
        spotidownloader_player::Engine::start(runtime.handle(), hooks)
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

    /// Loads the large cover of the track with the address `uri`.
    pub fn load_player_cover(&self, uri: String, url: String) {
        let ui = self.shared.ui.clone();
        self.spawn(async move {
            let file = artwork::cached(&covers_dir(), &url, PLAYER_COVER);
            if let Some(art) = load_artwork(Some(url), PLAYER_COVER).await {
                ui.run(move |app| crate::playback::show_cover(app, &uri, art, file));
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

/// Returns once there is Wi-Fi, or none if `wanted` is false.
async fn wifi(wanted: bool) {
    while platform::on_wifi() != wanted {
        tokio::time::sleep(WIFI_CHECK).await;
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
        self.client(cancel).await.map(Source::Spotify)
    }

    async fn open(
        &self,
        id: i32,
        link: &str,
        limit: usize,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if limit == usize::MAX && self.open_kept(id, link, cancel).await {
            return Ok(());
        }
        let client = self.source(cancel).await?;
        let found = tokio::select! {
            () = cancel.cancelled() => return Err(Error::Cancelled),
            found = within(RESOLVE_TIMEOUT, client.resolve(link)) => found?,
        };
        let (info, jobs) = self.rows(&found, limit);
        let (kind, title, artist) = (found.kind, found.title, found.artist);
        let (uri, cover_url) = (found.uri, found.cover_url.clone());
        let (about, editable) = (found.about, found.editable);
        let known = jobs.clone();
        self.ui.run(move |app| {
            library::update(app, id, |collection| {
                collection.kind = kind.into();
                collection.title = title.into();
                collection.artist = artist.into();
                collection.info = info.into();
                collection.about = about.into();
                collection.editable = editable;
                collection.loading = false;
            });
            let row =
                |(number, (id, job)): (i32, &(i32, Job))| library::placeholder(*id, number, job);
            library::set_tracks(app, id, (1..).zip(&known).map(row).collect());
            library::set_jobs(known);
            library::set_source(app, id, &uri, cover_url);
        });

        self.show_list_cover(id, found.cover_url).await;
        self.load_details(id, jobs, cancel).await?;
        self.keep_list(id, link).await;
        Ok(())
    }

    async fn show_list_cover(&self, id: i32, url: Option<String>) {
        if let Some(art) = load_artwork(url, PAGE_COVER).await {
            self.ui.run(move |app| {
                library::update(app, id, |collection| {
                    collection.tint = art.tint;
                    collection.cover = Image::from_rgb8(art.pixels);
                })
            });
        }
    }

    /// Shows a list as it was the last time and then looks what is new.
    /// Returns whether there was one.
    async fn open_kept(&self, id: i32, link: &str, cancel: &CancellationToken) -> bool {
        // An album stays as it is, and a playlist changes rarely within
        // minutes.
        const ALBUM: Duration = Duration::from_secs(30 * 24 * 60 * 60);
        const OTHER: Duration = Duration::from_secs(5 * 60);
        let key = format!("list {link}");
        let kept = move || cache::get::<SavedCollection>(&key);
        let Ok(Some((list, age))) = tokio::task::spawn_blocking(kept).await else {
            return false;
        };
        let fresh = age < if list.kind == "Album" { ALBUM } else { OTHER };
        let cover_url = list.cover_url.clone();
        let count = list.tracks.len() as i32;
        let first = self.next_track.fetch_add(count, Ordering::Relaxed);
        self.ui
            .run(move |app| library::show_kept(app, id, list, first));
        self.show_list_cover(id, cover_url.clone()).await;
        if fresh {
            return true;
        }
        match self.renew(id, link, cover_url, cancel).await {
            Ok(()) => self.keep_list(id, link).await,
            // There is something to see, so this is no failure.
            Err(e) => log::warn!("cannot renew {link}: {e}"),
        }
        true
    }

    async fn renew(
        &self,
        id: i32,
        link: &str,
        old_cover: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let client = self.source(cancel).await?;
        let found = tokio::select! {
            () = cancel.cancelled() => return Err(Error::Cancelled),
            found = within(RESOLVE_TIMEOUT, client.resolve(link)) => found?,
        };
        let (info, jobs) = self.rows(&found, usize::MAX);
        let (title, artist, about) = (found.title, found.artist, found.about);
        let (uri, editable, cover_url) = (found.uri, found.editable, found.cover_url);
        let url = cover_url.clone();
        let (sender, unknown) = tokio::sync::oneshot::channel();
        self.ui.run(move |app| {
            library::update(app, id, |list| {
                list.title = title.into();
                list.artist = artist.into();
                list.about = about.into();
                list.editable = editable;
            });
            library::merge(app, id, &info, jobs);
            library::set_source(app, id, &uri, url);
            let _ = sender.send(library::without_details(id));
        });
        if cover_url != old_cover {
            self.show_list_cover(id, cover_url).await;
        }
        let unknown = unknown.await.unwrap_or_default();
        self.load_details(id, unknown, cancel).await
    }

    /// Keeps a list for the next time, if everything is known about it.
    async fn keep_list(&self, id: i32, link: &str) {
        let (sender, list) = tokio::sync::oneshot::channel();
        self.ui.run(move |_| {
            let _ = sender.send(library::to_keep(id));
        });
        if let Ok(Some(list)) = list.await {
            let key = format!("list {link}");
            let _ = tokio::task::spawn_blocking(move || cache::put(&key, &list)).await;
        }
    }

    /// Describes how many tracks there are and gives them ids.
    fn rows(&self, found: &Collection, limit: usize) -> (String, Vec<(i32, Job)>) {
        let available = found.jobs.len();
        let next = || self.next_track.fetch_add(1, Ordering::Relaxed);
        let taken = found.jobs.iter().take(limit);
        let jobs: Vec<(i32, Job)> = taken.map(|job| (next(), job.clone())).collect();
        let info = match found.kind {
            "Track" | "Episode" => String::new(),
            "Podcast" => count(jobs.len(), available, "episode"),
            "Audiobook" => count(jobs.len(), available, "chapter"),
            _ => count(jobs.len(), available, "song"),
        };
        (info, jobs)
    }

    /// Many tracks at once, beginning with those on screen.
    async fn load_details(
        &self,
        id: i32,
        mut jobs: Vec<(i32, Job)>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let loading = || self.loading.lock().unwrap_or_else(PoisonError::into_inner);
        if jobs.is_empty() || !loading().insert(id) {
            return Ok(());
        }
        let work = async {
            while !jobs.is_empty() {
                let (sender, first) = tokio::sync::oneshot::channel();
                self.ui.run(move |_| {
                    let _ = sender.send(library::first_visible(id));
                });
                let first = first.await.ok().flatten().unwrap_or(0);
                let start = jobs.iter().position(|(id, _)| *id >= first).unwrap_or(0);
                let end = jobs.len().min(start + Client::DETAILS);
                let (ids, batch): (Vec<i32>, Vec<Job>) = jobs.drain(start..end).unzip();
                let client = self.source(cancel).await?;
                let details = match in_time(client.details(&batch)).await {
                    Ok(details) => details,
                    Err(e) if e.is_rate_limit() => return Err(e),
                    Err(_) => {
                        tokio::time::sleep(ONLINE_CHECK).await;
                        in_time(self.source(cancel).await?.details(&batch)).await?
                    }
                };
                // Without details, downloading may still work through an
                // alternative.
                let known = ids.into_iter().zip(details);
                let known: Vec<_> = known.filter_map(|(id, d)| Some((id, d?))).collect();
                self.ui.run(move |app| library::set_details(app, id, known));
                tokio::time::sleep(DETAILS_PAUSE).await;
            }
            Ok(())
        };
        let done = tokio::select! {
            () = cancel.cancelled() => Err(Error::Cancelled),
            done = work => done,
        };
        loading().remove(&id);
        match done {
            // The list itself is there, so this is no failure.
            Err(e) => {
                log::warn!("cannot load all details: {e}");
                Ok(())
            }
            done => done,
        }
    }

    /// Adds new tracks to a collection and returns how many there are.
    async fn update(
        &self,
        id: i32,
        uri: &str,
        limit: usize,
        cancel: &CancellationToken,
    ) -> Result<usize> {
        let client = self.source(cancel).await?;
        let found = tokio::select! {
            () = cancel.cancelled() => return Err(Error::Cancelled),
            found = within(RESOLVE_TIMEOUT, client.resolve(uri)) => found?,
        };
        let (info, jobs) = self.rows(&found, limit);
        let (sender, added) = tokio::sync::oneshot::channel();
        self.ui.run(move |app| {
            let added = library::merge(app, id, &info, jobs);
            let _ = sender.send(added.len());
            if !added.is_empty() {
                library::found_new(id, added);
            }
        });
        Ok(added.await.unwrap_or(0))
    }

    async fn is_connected(&self) -> bool {
        let client = self.client.lock().await;
        client.as_ref().is_some_and(Client::is_connected)
    }

    /// Leaves Spotify alone for a while.
    async fn take_break(&self, id: i32, minutes: u64, cancel: &CancellationToken) {
        self.ui.log(format!(
            "  Spotify wants fewer requests, waiting {minutes} minutes"
        ));
        self.ui.track(id, move |track| {
            track.state = TrackState::Waiting;
            track.detail = format!("Spotify wants a break, waiting {minutes} min").into();
        });
        tokio::select! {
            () = cancel.cancelled() => {}
            () = tokio::time::sleep(Duration::from_secs(minutes * 60)) => {}
        }
    }

    /// Returns whether there was no connection to wait for. A cancel ends it.
    async fn wait_until_online(&self, id: i32, cancel: &CancellationToken) -> bool {
        let mut waited = false;
        while !tokio::task::spawn_blocking(online).await.unwrap_or(true) {
            if !waited {
                self.ui.log("  no connection, waiting for it".into());
            }
            waited = true;
            self.ui.track(id, |track| {
                track.state = TrackState::Waiting;
                track.detail = "Waiting for the connection".into();
            });
            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(ONLINE_CHECK) => {}
            }
        }
        waited
    }

    async fn fetch(
        &self,
        id: i32,
        job: &Job,
        batch: &Downloads,
        cancel: &CancellationToken,
    ) -> Result<Saved> {
        self.ui.track(id, |track| {
            track.state = TrackState::Active;
            track.progress = 0.0;
            track.eta = "".into();
            track.detail = "Starting…".into();
        });
        if crate::demo::active() {
            return self.pretend(id).await;
        }
        let client = self.client(cancel).await?;
        let ui = self.ui.clone();
        let runtime = tokio::runtime::Handle::current();
        let chosen = batch.output_dir.clone();
        let events: EventSink = Arc::new(move |event| match event {
            Event::CoverSaved { path, folder } => {
                let done = platform::deliver_cover(&path, chosen.as_deref(), folder.as_deref());
                if let Err(e) = done {
                    ui.log(format!("  warning: {e}"));
                }
            }
            event => show_event(&ui, &runtime, id, event),
        });
        let dir = platform::working_dir(batch.output_dir.as_deref());
        client
            .download(job, &dir, &batch.options, cancel, &events)
            .await
    }

    /// Shows a download of the demo, without a file.
    async fn pretend(&self, id: i32) -> Result<Saved> {
        for step in 1..=20u8 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            self.ui.track(id, move |track| {
                track.progress = f32::from(step) / 20.0;
                track.detail = format!("{:.1} MB / 8.0 MB", f32::from(step) * 0.4).into();
            });
        }
        Ok(Saved {
            path: "demo.ogg".into(),
            folder: None,
            existing: true,
            lyrics: None,
        })
    }

    /// Returns whether Spotify was asked for a file.
    async fn download(&self, track: Queued, batch: &Downloads) -> bool {
        let Queued { id, job, known } = track;
        if batch.cancel.is_cancelled() || self.halted.load(Ordering::Relaxed) {
            self.ui.fail(id, &Error::Cancelled);
            return false;
        }
        if let Some((folder, name)) = find_known(&job, known, &batch.options).await {
            self.ui.log(format!("Already there: {name}"));
            self.ui.track(id, move |track| {
                track.state = TrackState::Done;
                track.progress = 1.0;
                track.detail = "Already downloaded".into();
                track.file = folder
                    .map_or(name.clone(), |f| format!("{f}/{name}"))
                    .into();
            });
            return false;
        }
        let mut reconnects = 0;
        let mut breaks = BREAKS.into_iter();
        let result = loop {
            if batch.wifi_only && !platform::on_wifi() {
                self.ui.track(id, |track| {
                    track.state = TrackState::Waiting;
                    track.progress = 0.0;
                    track.detail = "Waiting for Wi-Fi".into();
                });
                tokio::select! {
                    () = batch.cancel.cancelled() => break Err(Error::Cancelled),
                    () = wifi(true) => {}
                }
            }
            // Losing the Wi-Fi only ends this attempt.
            let attempt = batch.cancel.child_token();
            tokio::select! {
                biased;
                result = self.fetch(id, &job, batch, &attempt) => match result {
                    Err(e) if e.is_rate_limit() => match breaks.next() {
                        Some(minutes) => self.take_break(id, minutes, &batch.cancel).await,
                        None => {
                            self.halted.store(true, Ordering::Relaxed);
                            break Err(e);
                        }
                    },
                    Err(e) if may_be_offline(&e) => {
                        let waited = self.wait_until_online(id, &batch.cancel).await;
                        let broken = !self.is_connected().await;
                        if batch.cancel.is_cancelled() {
                            break Err(Error::Cancelled);
                        }
                        if waited {
                            // The old session does not notice that it is dead.
                            *self.client.lock().await = None;
                        } else if broken && reconnects < MAX_RECONNECTS {
                            reconnects += 1;
                        } else {
                            break Err(e);
                        }
                    }
                    result => break result,
                },
                () = wifi(false), if batch.wifi_only => attempt.cancel(),
            }
        };
        let existing = matches!(&result, Ok(saved) if saved.existing);
        let delivered = match result {
            Ok(saved) => deliver(saved, batch.output_dir.clone(), self.ui.clone()).await,
            Err(e) => Err(e),
        };
        match delivered {
            Ok((detail, file)) => {
                self.refused.store(0, Ordering::Relaxed);
                self.ui.track(id, move |track| {
                    track.state = TrackState::Done;
                    track.progress = 1.0;
                    track.eta = "".into();
                    track.detail = detail.into();
                    track.file = file.into();
                })
            }
            Err(e) => {
                if matches!(e, Error::NoKey) {
                    let refused = self.refused.fetch_add(1, Ordering::Relaxed) + 1;
                    if refused >= MAX_REFUSED {
                        self.halted.store(true, Ordering::Relaxed);
                    }
                }
                // Not about this track alone.
                let halted = self.halted.load(Ordering::Relaxed);
                if halted
                    || matches!(
                        e,
                        Error::Connect(_) | Error::SignIn(_) | Error::PremiumRequired(_)
                    )
                {
                    self.report(&e);
                }
                self.ui.fail(id, &e)
            }
        }
        !existing
    }
}

async fn find_known(
    job: &Job,
    known: Option<(Known, Offer)>,
    options: &Options,
) -> Option<(Option<String>, String)> {
    let (known, offer) = known?;
    let (job, options) = (job.clone(), options.clone());
    tokio::task::spawn_blocking(move || known.find(&job, &offer, &options))
        .await
        .ok()?
}

/// Errors that a missing connection can lead to.
fn may_be_offline(error: &Error) -> bool {
    use std::io::ErrorKind::{PermissionDenied, StorageFull};
    match error {
        Error::Cancelled | Error::PremiumRequired(_) => false,
        Error::Unavailable(_) | Error::Unsupported(_) | Error::NoKey => false,
        Error::Io(e) => !matches!(e.kind(), PermissionDenied | StorageFull),
        _ => true,
    }
}

/// Puts the finished file in its place. Returns a description and where it is
/// below the download folder.
async fn deliver(saved: Saved, chosen: Option<PathBuf>, ui: Ui) -> Result<(String, String)> {
    tokio::task::spawn_blocking(move || {
        let file = &saved.path;
        let folder = saved.folder.as_deref();
        let within = |name: &str| match folder {
            Some(folder) => format!("{folder}/{name}"),
            None => name.to_string(),
        };
        if saved.existing {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            return Ok(("Already downloaded".to_string(), within(&name)));
        }
        let size = std::fs::metadata(file)?.len();
        let format = file.extension().unwrap_or_default().to_string_lossy();
        let detail = format!("{} · {}", format.to_uppercase(), mib(size));
        let name = platform::deliver(file, chosen.as_deref(), folder)?;
        if let Some(lyrics) = &saved.lyrics {
            let done = platform::deliver_lyrics(lyrics, chosen.as_deref(), folder, &name);
            if let Err(e) = done {
                ui.log(format!("  warning: {e}"));
            }
        }
        Ok((detail, within(&name)))
    })
    .await
    .unwrap_or_else(|e| Err(Error::Other(e.to_string())))
}

fn show_event(ui: &Ui, runtime: &tokio::runtime::Handle, id: i32, event: Event) {
    match event {
        Event::Started {
            title,
            artist,
            album,
            duration_ms,
            cover_url,
            file_name,
            is_fallback,
            existing,
        } => {
            let action = if existing {
                "Already there"
            } else {
                "Downloading"
            };
            ui.log(format!("{action}: {file_name}"));
            if is_fallback {
                ui.log("  wanted format not offered, using another one".into());
            }
            ui.track(id, move |track| {
                track.title = title.into();
                track.artist = artist.into();
                track.album = album.into();
                track.duration = duration(duration_ms).into();
                track.detail = "Starting…".into();
            });
            if let Some(url) = cover_url.clone() {
                ui.run(move |_| library::set_cover_url(id, url));
            }
            let ui = ui.clone();
            runtime.spawn(async move {
                if let Some(art) = load_artwork(cover_url, ROW_COVER).await {
                    ui.run(move |app| {
                        library::show_cover(app, id, Some(Image::from_rgb8(art.pixels)));
                    });
                }
            });
        }
        Event::Progress {
            written,
            total,
            resumed,
            elapsed_ms,
        } => ui.track(id, move |track| {
            track.progress = written as f32 / total.max(1) as f32;
            let elapsed = (elapsed_ms as f64).max(1.0) / 1000.0;
            let speed = (written - resumed) as f64 / elapsed;
            let eta = eta_text((total.max(1) as f64 - written as f64) / speed.max(1.0));
            track.eta = eta.clone().into();
            track.detail = format!("{} / {} · {} left", mib(written), mib(total), eta).into();
        }),
        Event::Warning(message) => ui.log(format!("  warning: {message}")),
        Event::CoverSaved { .. } => {}
        Event::Retrying { error, attempt } => {
            ui.log(format!("  {error}, retrying after attempt {attempt}"));
            ui.track(id, |track| {
                track.eta = "".into();
                track.detail = "Retrying…".into();
            });
        }
        Event::Finished { path, .. } => {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            ui.log(format!("  finished {name}"));
        }
    }
}

/// Small copies of the covers in the library.
/// Where a copy of this cover is, if it was shown before.
pub fn cover_file(url: &str, size: u32) -> PathBuf {
    artwork::cached(&covers_dir(), url, size)
}

/// A copy of this cover that is there, whatever its size.
pub fn any_cover_file(url: &str) -> Option<PathBuf> {
    let sizes = [
        crate::covers::ROW,
        crate::covers::CARD,
        crate::covers::CARD / 2,
        PLAYER_COVER,
    ];
    let mut files = sizes.into_iter().map(|size| cover_file(url, size));
    files.find(|file| file.exists())
}

fn covers_dir() -> PathBuf {
    platform::settings_path().with_file_name("covers")
}

/// The last profile picture, to show it before the next connection.
fn profile_path() -> PathBuf {
    platform::settings_path().with_file_name("profile-picture")
}

/// Shows the saved profile picture, or none.
pub fn show_saved_profile(app: &App) {
    let picture = std::fs::read(profile_path())
        .ok()
        .and_then(|bytes| artwork::round(&bytes, PROFILE_PICTURE).ok());
    app.set_profile_picture(picture.map(Image::from_rgba8).unwrap_or_default());
}

/// Made up once, so that Spotify does not see a new device every time.
fn device_id() -> Option<String> {
    let path = platform::settings_path().with_file_name("device");
    if let Ok(id) = std::fs::read_to_string(&path) {
        if id.len() == 32 {
            return Some(id);
        }
    }
    let id = format!("{:032x}", rand::random::<u128>());
    std::fs::write(&path, &id)
        .inspect_err(|e| log::warn!("cannot keep the device id: {e}"))
        .ok()?;
    Some(id)
}

fn forget_profile() {
    let _ = std::fs::remove_file(profile_path());
}

/// Loads the profile picture. Only decoration, so failures are just logged.
async fn update_profile(ui: Ui, client: Client) {
    let url = match in_time(client.profile_picture()).await {
        Ok(url) => url,
        Err(e) => return log::warn!("cannot load the profile: {e}"),
    };
    let saved = tokio::task::spawn_blocking(move || -> Result<()> {
        let Some(url) = url else {
            forget_profile();
            return Ok(());
        };
        let bytes = spotidownloader_core::fetch_image(&url)?;
        let path = profile_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Ok(std::fs::write(path, bytes)?)
    });
    match saved.await {
        Ok(Ok(())) => ui.run(show_saved_profile),
        Ok(Err(e)) => log::warn!("cannot load the profile picture: {e}"),
        Err(e) => log::warn!("cannot load the profile picture: {e}"),
    }
}

async fn load_artwork(url: Option<String>, size: u32) -> Option<Artwork> {
    let url = url?;
    let loaded =
        tokio::task::spawn_blocking(move || artwork::load_cached(&covers_dir(), &url, size)).await;
    match loaded.ok()? {
        Ok(art) => Some(art),
        Err(e) => {
            log::warn!("cannot load a cover: {e}");
            None
        }
    }
}

fn count(taken: usize, available: usize, what: &str) -> String {
    match (taken, available) {
        (1, 1) => format!("1 {what}"),
        (taken, available) if taken < available => {
            format!("first {taken} of {available} {what}s")
        }
        (_, available) => format!("{available} {what}s"),
    }
}

/// Error text that says what to do about it.
fn explain(error: &Error) -> String {
    match error {
        e if e.is_rate_limit() => {
            "Spotify is limiting the requests. Wait a few hours before you go on.".to_string()
        }
        Error::PremiumRequired(kind) => format!(
            "Spotify Premium is required, but you are signed in with a '{kind}' account. \
             Log out and use a Premium account."
        ),
        Error::Connect(_) => "Could not connect to Spotify. Check your internet connection, or \
             log out and in again."
            .to_string(),
        Error::Http(_) => format!("{error}. Check your internet connection."),
        Error::Io(e) => match e.kind() {
            std::io::ErrorKind::PermissionDenied => {
                "No permission to write there. Choose another folder.".to_string()
            }
            std::io::ErrorKind::StorageFull => {
                "The disk is full. Free some space or choose another folder.".to_string()
            }
            _ => e.to_string(),
        },
        _ => error.to_string(),
    }
}

pub fn duration(ms: u32) -> String {
    let seconds = ms / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

/// "m:ss", or "h:mm:ss" for an hour or more, or "?" while unknown.
fn eta_text(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "?".into();
    }
    let secs = secs.round() as u64;
    let (hours, minutes, seconds) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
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

    #[test]
    fn formats_values() {
        assert_eq!(duration(61_000), "1:01");
        assert_eq!(duration(3_600_000), "60:00");
        assert_eq!(mib(1024 * 1024 * 3 / 2), "1.5 MB");
    }

    #[test]
    fn waits_only_for_the_connection() {
        let io = |kind| Error::Io(std::io::Error::from(kind));
        assert!(may_be_offline(&io(std::io::ErrorKind::UnexpectedEof)));
        assert!(!may_be_offline(&io(std::io::ErrorKind::StorageFull)));
        assert!(!may_be_offline(&Error::Unavailable("gone".into())));
        assert!(!may_be_offline(&Error::Cancelled));
    }

    #[test]
    fn describes_counts_and_errors() {
        assert_eq!(count(1, 1, "song"), "1 song");
        assert_eq!(count(12, 12, "episode"), "12 episodes");
        assert_eq!(count(5, 12, "song"), "first 5 of 12 songs");
        let error = Error::PremiumRequired("free".into());
        assert!(explain(&error).contains("Log out"));
    }
}
