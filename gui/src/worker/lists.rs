//! Looks up what is behind a link, and what is new in known lists.

use std::sync::atomic::Ordering;
use std::sync::PoisonError;
use std::time::Duration;

use slint::Image;
use spotiplayer_core::{youtube, CancellationToken, Client, Collection, Error, Job, Result};

use super::covers::load_artwork;
use super::downloads::ONLINE_CHECK;
use super::text::count;
use super::{in_time, within, Shared, PAGE_COVER};
use crate::store::SavedCollection;
use crate::{cache, library};

/// Between two requests for the details of many tracks.
const DETAILS_PAUSE: Duration = Duration::from_millis(250);

/// Looking up an artist takes many requests.
pub(super) const RESOLVE_TIMEOUT: Duration = Duration::from_secs(180);

impl Shared {
    pub(super) async fn open(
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
        // Songs of YouTube Music are only known in full once their list was read,
        // and files are named after that.
        let fresh =
            !youtube::is(&list.uri) && age < if list.kind == "Album" { ALBUM } else { OTHER };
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
    pub(super) async fn load_details(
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
    pub(super) async fn update(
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
}
