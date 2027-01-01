//! Downloads the songs of a list one after the other, and waits when Spotify or
//! the connection need it.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use slint::Image;
use spotiplayer_core::{
    online, youtube, CancellationToken, Client, Error, Event, EventSink, Job, Known, Offer,
    Options, Result, Saved,
};

use super::covers::load_artwork;
use super::text::{duration, eta_text, mib};
use super::{Shared, Ui, ROW_COVER};
use crate::{library, platform, TrackState};

const WIFI_CHECK: Duration = Duration::from_secs(3);

/// How often to look whether the connection is back.
pub(super) const ONLINE_CHECK: Duration = Duration::from_secs(5);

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
    /// The file of another list with the same song.
    pub file: Option<String>,
}

/// Returns once there is Wi-Fi, or none if `wanted` is false.
async fn wifi(wanted: bool) {
    while platform::on_wifi() != wanted {
        tokio::time::sleep(WIFI_CHECK).await;
    }
}

impl Shared {
    pub(super) async fn is_connected(&self) -> bool {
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
        if youtube::is(&job.uri.to_uri()) {
            let (job, options, cancel) = (job.clone(), batch.options.clone(), cancel.clone());
            let covers = self.covers.clone();
            let load = move || youtube::download(&job, &dir, &options, &covers, &cancel, &events);
            let done = tokio::task::spawn_blocking(load).await;
            return done.unwrap_or_else(|e| Err(Error::Other(e.to_string())));
        }
        let client = self.client(cancel).await?;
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
    pub(super) async fn download(&self, track: Queued, batch: &Downloads) -> bool {
        let Queued {
            id,
            job,
            known,
            file,
        } = track;
        if batch.cancel.is_cancelled() || self.halted.load(Ordering::Relaxed) {
            self.ui.fail(id, &Error::Cancelled);
            return false;
        }
        let uri = job.uri.to_uri();
        // Another list may have got it since this one began to wait.
        let file = self
            .fetched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&uri)
            .cloned()
            .or(file);
        let offer = known.as_ref().map(|(_, offer)| offer);
        if let Some(file) = file.filter(|file| fits(file, &batch.options, offer)) {
            if is_there(batch.output_dir.clone(), file.clone()).await {
                self.ui.log(format!("Already there: {file}"));
                self.ui.track(id, move |track| {
                    track.state = TrackState::Done;
                    track.progress = 1.0;
                    track.detail = "Already downloaded".into();
                    track.file = file.into();
                });
                return false;
            }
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
                self.fetched
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(uri, file.clone());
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
                if youtube::is_blocked(&e) {
                    self.halted.store(true, Ordering::Relaxed);
                }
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

/// Whether this file is in the format the user wants.
fn fits(file: &str, options: &Options, offer: Option<&Offer>) -> bool {
    let extension = file.rsplit_once('.').map_or("", |(_, extension)| extension);
    options.takes(&extension.to_lowercase(), offer)
}

/// The user may have deleted it or chosen another folder.
async fn is_there(chosen: Option<PathBuf>, file: String) -> bool {
    let open = move || platform::open_audio(chosen.as_deref(), &file).is_ok();
    tokio::task::spawn_blocking(open).await.unwrap_or(false)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_only_for_the_connection() {
        let io = |kind| Error::Io(std::io::Error::from(kind));
        assert!(may_be_offline(&io(std::io::ErrorKind::UnexpectedEof)));
        assert!(!may_be_offline(&io(std::io::ErrorKind::StorageFull)));
        assert!(!may_be_offline(&Error::Unavailable("gone".into())));
        assert!(!may_be_offline(&Error::Cancelled));
    }
}
