//! Saves audio as files.

use std::collections::{BTreeSet, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use librespot_audio::{AudioDecrypt, AudioFile};
use librespot_core::error::ErrorKind;
use librespot_core::{FileId, SpotifyId, SpotifyUri};
use librespot_metadata::audio::{AudioFileFormat, AudioFiles, AudioItem, UniqueFields};
use librespot_metadata::{Album, Artist, Metadata};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::client::{
    cover_of, resolve_item, run_blocking, tags_of, Client, Job, Known, EXTRAS_TIMEOUT,
};
use crate::format::{choose, data_rate, extension, select_format, Offer, Quality};
use crate::lyrics::{self, Lyrics};
use crate::naming::{base_name, from_pattern, unique_path, Names};
use crate::tags::{self, TrackTags};
use crate::{Error, FormatPreference, Result};

/// Spotify prefixes OGG Vorbis streams with a custom packet holding
/// normalisation data; the real stream starts at 0xa7 (see
/// `SPOTIFY_OGG_HEADER_END` in the player).
const OGG_HEADER_BYTES: u64 = 0xa7;
/// Covers kept in memory; tracks of an album follow each other.
const MAX_COVERS: usize = 16;
/// Failed downloads are always retried, but the wait between attempts never
/// grows past a few minutes, however many attempts have passed.
const RETRY_MAX_WAIT_SECS: u64 = 300;
/// How often the audio key is requested before giving up. Spotify refuses
/// keys asked for in quick succession; patience is the cure.
const KEY_ATTEMPTS: u32 = 3;
const PROGRESS_STEP: u64 = 256 * 1024;

/// Unfinished downloads wait in this folder below the download folder, to go
/// on later.
const PARTS_DIR: &str = ".spotidownloader";
/// Older ones are not going to be continued any more.
const PART_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The end of a file may not have reached the disk when the computer went off,
/// so this much is loaded again.
const PART_OVERLAP: u64 = 64 * 1024;
/// An attempt that got this far does not count as failed.
const REAL_PROGRESS: u64 = 1024 * 1024;

/// After as many albums without any genre, no more are asked for: Spotify may
/// not send them at all, and every request counts.
const MAX_GENRE_MISSES: u32 = 5;

/// Looks for an earlier download: takes the folder below the download folder,
/// the name, the extension and the length in milliseconds, and returns the
/// file's name. May block.
pub type Lookup = Arc<dyn Fn(Option<&str>, &str, &str, u32) -> Option<String> + Send + Sync>;

#[derive(Clone)]
pub struct Options {
    pub format: FormatPreference,
    pub quality: Quality,
    pub write_tags: bool,
    /// Random pause between consecutive downloads, in seconds (both ends
    /// included), so as not to get rate-limited by Spotify; `None` is no
    /// pause.
    pub pace: Option<(u64, u64)>,
    /// Tracks found by this are not downloaded again.
    pub existing: Option<Lookup>,
    /// Writes lyrics into the tags, and synced ones also into a `.lrc` file.
    pub lyrics: bool,
    /// Pattern for folders and file names, see
    /// [`check_pattern`](crate::naming::check_pattern); empty for the usual
    /// ones.
    pub pattern: String,
}

/// A finished download.
#[derive(Clone, Debug)]
pub struct Saved {
    pub path: PathBuf,
    /// Below the output directory, with `/` between the parts.
    pub folder: Option<String>,
    /// It was already there; `path` is where it would have been written.
    pub existing: bool,
    /// The file with the lyrics.
    pub lyrics: Option<PathBuf>,
}

/// A random pause of at least `pace.0` and at most `pace.1` seconds.
pub fn pace_delay(pace: (u64, u64)) -> Duration {
    let (min, max) = (pace.0.min(pace.1), pace.1.max(pace.0));
    Duration::from_secs(min + rand::random::<u64>() % (max.saturating_sub(min) + 1))
}

/// Progress of a single [`Job`].
#[derive(Clone, Debug)]
pub enum Event {
    Started {
        title: String,
        artist: String,
        album: String,
        duration_ms: u32,
        cover_url: Option<String>,
        file_name: String,
        /// The wanted format was not offered, so this is another one.
        is_fallback: bool,
        /// It is already there, so nothing is downloaded.
        existing: bool,
    },
    Progress {
        written: u64,
        total: u64,
        /// How much of it was there from an earlier attempt, which must not
        /// count for the speed.
        resumed: u64,
        /// Milliseconds since the copy of this file began, so front ends can
        /// show a speed and an estimate of the time left without keeping
        /// their own clocks.
        elapsed_ms: u64,
    },
    Warning(String),
    /// The cover of an album was saved here; not sent when it already existed.
    /// Comes from a thread that may block.
    CoverSaved {
        path: PathBuf,
        /// As in [`Saved`].
        folder: Option<String>,
    },
    Retrying {
        error: String,
        attempt: u32,
    },
    Finished {
        path: PathBuf,
        written: u64,
    },
}

/// Receives events, possibly from another thread. Front ends typically
/// forward them into a channel.
pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;
impl Known {
    /// Folder and file name, without extension.
    fn target(&self, job: &Job, pattern: &str) -> (Option<String>, String) {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            let number = self.number.filter(|_| job.numbered);
            let base = base_name(&self.artist, &self.title, number);
            return (job.subdir.clone(), base);
        }
        // The albums of an artist are below a folder for the artist.
        let subdir = job.subdir.as_deref().unwrap_or_default();
        let names = Names {
            artist: &self.artist,
            album_artist: &self.album_artist,
            album: &self.album,
            title: &self.title,
            collection: subdir.rsplit('/').next().unwrap_or_default(),
            number: self.number,
            disc: self.disc,
        };
        from_pattern(pattern, &names)
    }

    /// Looks for an earlier download without asking Spotify. Returns the
    /// folder and the name of the file. May block.
    pub fn find(
        &self,
        job: &Job,
        offer: &Offer,
        options: &Options,
    ) -> Option<(Option<String>, String)> {
        let lookup = options.existing.as_ref()?;
        let offered = |format| offer.formats.contains(&format);
        let format = choose(offered, options.format, options.quality)?;
        let (folder, base) = self.target(job, &options.pattern);
        let ext = extension(format);
        let name = lookup(folder.as_deref(), &base, ext, offer.duration_ms)?;
        Some((folder, name))
    }
}

/// Covers, each downloaded once, however many tracks use them. Cloning is
/// cheap: it shares the map, as the [`Client`] is cloned for its workers.
#[derive(Clone, Default)]
pub struct CoverCache(Arc<Mutex<HashMap<String, Arc<Vec<u8>>>>>);

impl CoverCache {
    /// The bytes of `url`, fetched at most once per address. Blocks.
    pub fn get_or_fetch(&self, url: &str) -> Result<Arc<Vec<u8>>> {
        if let Some(bytes) = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(url)
        {
            return Ok(bytes.clone());
        }
        let bytes: Arc<Vec<u8>> = Arc::new(crate::fetch_image(url)?);
        let mut covers = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if covers.len() >= MAX_COVERS {
            covers.clear();
        }
        covers.insert(url.to_string(), bytes.clone());
        Ok(bytes)
    }
}

#[derive(Default)]
pub(crate) struct Genres {
    /// By album.
    known: HashMap<String, Option<String>>,
    misses: u32,
}

impl Genres {
    /// The answer, if there is no need to ask.
    fn get(&self, album: &str) -> Option<Option<String>> {
        match self.known.get(album) {
            Some(genre) => Some(genre.clone()),
            None => (self.misses >= MAX_GENRE_MISSES).then_some(None),
        }
    }

    fn set(&mut self, album: String, genre: Option<String>) {
        match genre {
            Some(_) => self.misses = 0,
            None => self.misses += 1,
        }
        self.known.insert(album, genre);
    }
}

/// Returns once the player needs no key.
async fn wait_for_player(claims: &watch::Sender<usize>, cancel: &CancellationToken) -> Result<()> {
    let mut claims = claims.subscribe();
    tokio::select! {
        () = cancel.cancelled() => Err(Error::Cancelled),
        // Fails only without a sender, which `claims` is.
        _ = claims.wait_for(|claims| *claims == 0) => Ok(()),
    }
}

impl Client {
    /// Downloads one job below `output_dir`.
    pub async fn download(
        &self,
        job: &Job,
        output_dir: &Path,
        options: &Options,
        cancel: &CancellationToken,
        events: &EventSink,
    ) -> Result<Saved> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(Error::Cancelled),
            result = self.download_inner(job, output_dir, options, cancel, events) => result,
        }
    }

    async fn download_inner(
        &self,
        job: &Job,
        output_dir: &Path,
        options: &Options,
        cancel: &CancellationToken,
        events: &EventSink,
    ) -> Result<Saved> {
        self.check_account()?;
        let item = resolve_item(&self.session, job.uri.clone()).await?;
        let track_id: SpotifyId = (&item.track_id).try_into().map_err(|e| {
            Error::Other(format!(
                "could not convert {} to a base62 id: {e}",
                item.track_id.to_uri()
            ))
        })?;
        let (format, file_id) = select_format(&item.files, options.format, options.quality)
            .ok_or_else(|| {
                Error::Unavailable(format!(
                    "{} is not available in any supported format",
                    item.name
                ))
            })?;

        let mut tags = tags_of(&item);
        let pattern = options.pattern.trim();
        let (folder, base) = Known::new(&tags).target(job, pattern);
        let ext = extension(format);
        let dir = match &folder {
            Some(folder) => output_dir.join(folder),
            None => output_dir.to_path_buf(),
        };

        let cover_url = cover_of(&item);
        let started = |file_name: String, existing: bool| Event::Started {
            title: item.name.clone(),
            artist: tags.artist.clone(),
            album: tags.album.clone(),
            duration_ms: item.duration_ms,
            cover_url: cover_url.clone(),
            file_name,
            is_fallback: !options.format.accepts(ext),
            existing,
        };
        if let Some(lookup) = options.existing.clone() {
            let (inside, base, length) = (folder.clone(), base.clone(), item.duration_ms);
            let found =
                run_blocking(move || Ok(lookup(inside.as_deref(), &base, ext, length))).await?;
            if let Some(name) = found {
                events(started(name.clone(), true));
                return Ok(Saved {
                    path: dir.join(name),
                    folder,
                    existing: true,
                    lyrics: None,
                });
            }
        }
        std::fs::create_dir_all(&dir)?;

        // Albums also get the cover as an image file next to the audio.
        // Folders of a pattern may be shared by several albums.
        let own_folder = pattern.is_empty()
            || pattern
                .rsplit_once(['/', '\\'])
                .is_some_and(|(folders, _)| {
                    folders.contains("{album}") || folders.contains("{collection}")
                });
        if let Some(cover_url) = job.cover_url.clone().filter(|_| own_folder) {
            let (dir, folder, cache) = (dir.clone(), folder.clone(), self.covers.clone());
            let sink = events.clone();
            run_blocking(move || {
                match save_cover(&dir, &cover_url, &cache) {
                    Ok(Some(path)) => sink(Event::CoverSaved { path, folder }),
                    Ok(None) => {}
                    Err(e) => sink(Event::Warning(format!("could not save the cover: {e}"))),
                }
                Ok(())
            })
            .await?;
        }

        events(started(format!("{base}.{ext}"), false));

        // CDN stalls can still time out even with the raised download
        // timeout; reopening reconnects, so retry a few times.
        // Each attempt goes on where the last one ended.
        let parts = output_dir.join(PARTS_DIR);
        remove_old_parts(&parts);
        let reached = Arc::new(AtomicU64::new(0));
        let sink: EventSink = {
            let (reached, events) = (reached.clone(), events.clone());
            Arc::new(move |event| {
                if let Event::Progress { written, .. } = event {
                    reached.store(written, Ordering::Relaxed);
                }
                events(event);
            })
        };
        // Failed downloads are always retried: refused keys, rate limits and
        // CDN stalls pass with patience. Only the user stopping, an account
        // problem or a track that Spotify simply has no file for ends the
        // loop; everything else is asked for again, however often it fails.
        let mut attempt = 0;
        let mut before = 0;
        let (mut part, written) = loop {
            attempt += 1;
            let done = self
                .fetch(file_id, track_id, &parts, format, cancel, &sink)
                .await;
            let now = reached.load(Ordering::Relaxed);
            if now > before + REAL_PROGRESS {
                before = now;
                attempt = 1;
            }
            match done {
                Ok(done) => break done,
                Err(e @ (Error::Cancelled | Error::PremiumRequired(_))) => return Err(e),
                Err(e @ (Error::Unavailable(_) | Error::Unsupported(_))) => return Err(e),
                Err(e) => {
                    events(Event::Retrying {
                        error: e.to_string(),
                        attempt,
                    });
                    // Wait longer with every attempt, up to a few minutes.
                    // Stopping ends the wait.
                    let wait = (3 * u64::from(attempt)).min(RETRY_MAX_WAIT_SECS);
                    sleep_or_cancel(Duration::from_secs(wait), cancel).await?;
                }
            }
        };

        let lyrics = match item.track_id {
            SpotifyUri::Track { .. } if options.lyrics => self.lyrics(track_id, events).await,
            _ => None,
        };
        let write_tags = options.write_tags;
        if write_tags {
            tags.genre = self.genre(&item).await;
        }
        let sink = events.clone();
        let cache = self.covers.clone();
        let (path, lyrics) = run_blocking(move || {
            if write_tags {
                tags.lyrics = lyrics.as_ref().map(|lyrics| lyrics.text.clone());
                // The same album cover is used by all of its tracks, and the
                // cache has it from the first one.
                tags.cover = cover_url.and_then(|url| match cache.get_or_fetch(&url) {
                    Ok(bytes) => Some(bytes.to_vec()),
                    Err(e) => {
                        sink(Event::Warning(format!("could not load the cover: {e}")));
                        None
                    }
                });
                match part.write_tags(tags) {
                    // The one without tags is renamed over it.
                    Ok(tagged) => part = tagged,
                    Err(e) => sink(Event::Warning(format!("could not write the tags: {e}"))),
                }
            }
            let path = unique_path(&dir, &base, ext);
            part.finish(&path)?;
            // Only works when nothing else is unfinished.
            let _ = std::fs::remove_dir(&parts);
            let mut file = None;
            if let Some(lyrics) = lyrics.filter(|lyrics| lyrics.synced) {
                let target = path.with_extension("lrc");
                match std::fs::write(&target, lyrics.text) {
                    Ok(()) => file = Some(target),
                    Err(e) => sink(Event::Warning(format!("could not save the lyrics: {e}"))),
                }
            }
            Ok((path, file))
        })
        .await?;
        events(Event::Finished {
            path: path.clone(),
            written,
        });
        Ok(Saved {
            path,
            folder,
            existing: false,
            lyrics,
        })
    }

    /// Genres belong to the album or else to its artist.
    async fn genre(&self, item: &AudioItem) -> Option<String> {
        let UniqueFields::Track {
            album_id, artists, ..
        } = &item.unique_fields
        else {
            return None;
        };
        let genres = || self.genres.lock().unwrap_or_else(PoisonError::into_inner);
        let album = album_id.to_uri();
        let known = genres().get(&album);
        if let Some(genre) = known {
            return genre;
        }
        let request = async {
            let found = Album::get(&self.session, album_id).await?.genres;
            match artists.first() {
                Some(artist) if found.is_empty() => {
                    Ok(Artist::get(&self.session, &artist.id).await?.genres)
                }
                _ => Ok(found),
            }
        };
        let found: std::result::Result<Vec<String>, librespot_core::Error> =
            tokio::time::timeout(EXTRAS_TIMEOUT, request)
                .await
                .unwrap_or_else(|_| Ok(Vec::new()));
        let genre = found.unwrap_or_else(|e| {
            log::debug!("no genre for {album}: {e}");
            Vec::new()
        });
        let genre = genre.into_iter().find(|genre| !genre.trim().is_empty());
        genres().set(album, genre.clone());
        genre
    }

    /// Many tracks have none, which is not worth a warning.
    async fn lyrics(&self, track_id: SpotifyId, events: &EventSink) -> Option<Lyrics> {
        let request = self.session.spclient().get_lyrics(&track_id);
        match tokio::time::timeout(EXTRAS_TIMEOUT, request).await {
            Ok(Ok(answer)) => lyrics::parse(&answer),
            Ok(Err(e)) if e.kind == ErrorKind::NotFound => None,
            Ok(Err(e)) => {
                events(Event::Warning(format!("could not load the lyrics: {e}")));
                None
            }
            Err(_) => {
                events(Event::Warning("could not load the lyrics in time".into()));
                None
            }
        }
    }

    /// Opens the encrypted file, fetches its audio key and writes the
    /// decrypted stream to a file in `parts`. An earlier attempt is continued.
    async fn fetch(
        &self,
        file_id: FileId,
        track_id: SpotifyId,
        parts: &Path,
        format: AudioFileFormat,
        cancel: &CancellationToken,
        events: &EventSink,
    ) -> Result<(PartFile, u64)> {
        let encrypted = AudioFile::open(&self.session, file_id, data_rate(format)).await?;
        let mut total = encrypted.get_stream_loader_controller()?.len() as u64;

        // Not every file is encrypted. If the key cannot be had, try the file
        // as it is — the same fallback the player uses in load_remote_track.
        // Spotify refuses keys asked for in quick succession, so ask a few
        // times with growing waits. Stopping ends a wait.
        let mut key = None;
        for asked in 1..=KEY_ATTEMPTS {
            wait_for_player(&self.claims, cancel).await?;
            match self.session.audio_key().request(track_id, file_id).await {
                Ok(found) => {
                    key = Some(found);
                    break;
                }
                Err(e) if asked < KEY_ATTEMPTS => {
                    let wait = 5 * u64::from(asked);
                    events(Event::Warning(format!(
                        "could not get the audio key ({e}); asking again in {wait} s"
                    )));
                    sleep_or_cancel(Duration::from_secs(wait), cancel).await?;
                }
                Err(e) => events(Event::Warning(format!("could not get the audio key ({e})"))),
            }
        }
        // What was written undecrypted cannot be continued with a key.
        let encrypted_only = key.is_none();
        let raw = if key.is_some() { "" } else { ".raw" };
        let ext = extension(format);
        let part = PartFile::open(parts, &format!("{file_id}{raw}.{ext}")).await?;
        let mut decrypted = AudioDecrypt::new(key, encrypted);

        let cancel = cancel.clone();
        let events = events.clone();
        // Reading blocks while the CDN delivers.
        run_blocking(move || {
            let mut part = part;
            // MP3 and FLAC streams start at byte 0.
            let mut skip = 0;
            if AudioFiles::is_ogg_vorbis(format) {
                skip = OGG_HEADER_BYTES;
                total = total.saturating_sub(OGG_HEADER_BYTES);
            }
            if encrypted_only {
                let mut head = [0; 4];
                decrypted.seek(SeekFrom::Start(skip))?;
                decrypted.read_exact(&mut head)?;
                if !is_audio(&head) {
                    return Err(Error::NoKey);
                }
                decrypted.seek(SeekFrom::Start(0))?;
            }
            let (file, start) = part.resume(total)?;
            if skip + start > 0 {
                decrypted.seek(SeekFrom::Start(skip + start))?;
            }
            let written = copy(decrypted, file, start, total, &cancel, &events)?;
            // A wrong key leaves a file that looks finished but is not audio.
            // Nothing of it is worth continuing, so the next attempt starts
            // over.
            if !starts_like_audio(&part.path)? {
                part.keep = false;
                return Err(Error::Other("the file is not audio".into()));
            }
            Ok((part, written))
        })
        .await
    }
}

/// Sleeps, unless the download is stopped first. The waits between attempts
/// are long enough that a stopped download should not have to sit through
/// them.
async fn sleep_or_cancel(duration: Duration, cancel: &CancellationToken) -> Result<()> {
    tokio::select! {
        () = tokio::time::sleep(duration) => Ok(()),
        () = cancel.cancelled() => Err(Error::Cancelled),
    }
}

/// Saves the album cover as `cover.<ext>` in `dir`, so players that look for
/// an image next to the audio find one. Skipped when it is already there,
/// which keeps an album's cover from being fetched once per track. The bytes
/// come from the cache, so an album's cover is fetched once per run at most.
fn save_cover(dir: &Path, url: &str, cache: &CoverCache) -> Result<Option<PathBuf>> {
    if dir.join("cover.png").exists() || dir.join("cover.jpg").exists() {
        return Ok(None);
    }
    let bytes = cache.get_or_fetch(url)?;
    // Name the file after what Spotify actually sent.
    let ext = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else {
        "jpg"
    };
    let path = dir.join(format!("cover.{ext}"));
    std::fs::write(&path, &*bytes)?;
    Ok(Some(path))
}

/// Whether a file starts like Ogg, FLAC or MP3, so it is not encrypted.
fn is_audio(head: &[u8; 4]) -> bool {
    matches!(head, b"OggS" | b"fLaC")
        || head.starts_with(b"ID3")
        || (head[0] == 0xff && head[1] & 0xe0 == 0xe0 && head[1] & 0x06 != 0)
}

fn starts_like_audio(path: &Path) -> Result<bool> {
    let mut head = [0; 4];
    File::open(path)?.read_exact(&mut head)?;
    Ok(is_audio(&head))
}

/// Files that are being written. A cancelled download may still be winding down
/// when the same track is started again.
static OPEN_PARTS: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn open_parts() -> std::sync::MutexGuard<'static, BTreeSet<PathBuf>> {
    OPEN_PARTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An unfinished download.
struct PartFile {
    path: PathBuf,
    /// Leave the file on drop, to continue it later.
    keep: bool,
}

impl PartFile {
    async fn open(dir: &Path, name: &str) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!("{name}.part"));
        for _ in 0..30 {
            if open_parts().insert(path.clone()) {
                return Ok(Self { path, keep: true });
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // The other one is stuck, so start over next to it.
        let id: u32 = rand::random();
        Ok(Self::temporary(dir.join(format!("{name}.{id:08x}.part"))))
    }

    fn temporary(path: PathBuf) -> Self {
        open_parts().insert(path.clone());
        Self { path, keep: false }
    }

    /// Opens the file for writing and returns where to go on.
    fn resume(&self, total: u64) -> Result<(File, u64)> {
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.path)?;
        let start = match file.metadata()?.len() {
            length if length <= total => length.saturating_sub(PART_OVERLAP),
            _ => 0,
        };
        file.set_len(start)?;
        file.seek(SeekFrom::Start(start))?;
        Ok((file, start))
    }

    /// Tags the file in place: it is moved aside, tagged, and moved back if
    /// the tags do not stick, so a failure half-way cannot damage the audio.
    /// Moving costs nothing where a copy would take time and twice the disk.
    fn write_tags(&self, tags: TrackTags) -> Result<PartFile> {
        let tagged = self.path.with_extension("tagged.part");
        std::fs::rename(&self.path, &tagged)?;
        open_parts().insert(tagged.clone());
        open_parts().remove(&self.path);
        if let Err(e) = tags::write(&tagged, tags) {
            // The tags did not stick; the audio goes back as it was.
            let _ = std::fs::rename(&tagged, &self.path);
            open_parts().insert(self.path.clone());
            return Err(Error::Other(e.to_string()));
        }
        Ok(PartFile {
            path: tagged,
            keep: false,
        })
    }

    fn finish(self, target: &Path) -> Result<()> {
        Ok(std::fs::rename(&self.path, target)?)
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
        open_parts().remove(&self.path);
    }
}

/// Removes unfinished downloads nobody came back to.
fn remove_old_parts(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        let age = std::fs::metadata(&path)
            .and_then(|data| data.modified())
            .ok()
            .and_then(|time| time.elapsed().ok());
        let part = path.extension().is_some_and(|ext| ext == "part");
        if part && age.is_some_and(|age| age > PART_LIFETIME) && !open_parts().contains(&path) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Writes the rest of a stream of `total` bytes, of which `start` are there.
fn copy(
    mut from: impl Read,
    mut file: File,
    start: u64,
    total: u64,
    cancel: &CancellationToken,
    events: &EventSink,
) -> Result<u64> {
    let mut buffer = vec![0u8; 64 * 1024];
    let mut written = start;
    let mut reported = start;
    let started = Instant::now();
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let n = from.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        file.write_all(&buffer[..n])?;
        written += n as u64;
        if written - reported >= PROGRESS_STEP {
            reported = written;
            events(Event::Progress {
                written,
                total,
                resumed: start,
                elapsed_ms: started.elapsed().as_millis() as u64,
            });
        }
    }
    file.flush()?;
    if written < total {
        return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
    }
    events(Event::Progress {
        written,
        total,
        resumed: start,
        elapsed_ms: started.elapsed().as_millis() as u64,
    });
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::KeyClaim;
    use std::process::Command;
    use std::sync::Mutex;

    fn files_in(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn copies_with_progress_and_renames() {
        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let sink: EventSink = Arc::new(move |event| {
            if let Event::Progress { written, total, .. } = event {
                log.lock().unwrap().push((written, total));
            }
        });
        let data = vec![7u8; 600 * 1024];
        let part = PartFile::temporary(dir.path().join("a.part"));
        let total = data.len() as u64;
        let cancel = CancellationToken::new();
        let (file, start) = part.resume(total).unwrap();
        assert_eq!(start, 0);
        copy(&data[..], file, 0, total, &cancel, &sink).unwrap();
        assert_eq!(seen.lock().unwrap().last(), Some(&(total, total)));

        let target = dir.path().join("a.ogg");
        part.finish(&target).unwrap();
        assert_eq!(std::fs::read(target).unwrap(), data);
        assert_eq!(files_in(dir.path()), 1);
    }

    #[tokio::test]
    async fn continues_an_unfinished_download() {
        let dir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..900 * 1024).map(|i| (i % 251) as u8).collect();
        let total = data.len() as u64;
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let sink: EventSink = Arc::new(move |_| stop.cancel());
        let part = PartFile::open(dir.path(), "a").await.unwrap();
        let (file, start) = part.resume(total).unwrap();
        let result = copy(&data[..], file, start, total, &cancel, &sink);
        assert!(matches!(result, Err(Error::Cancelled)));

        // While it is in use, another one starts from the beginning.
        let other = PartFile::open(dir.path(), "a").await.unwrap();
        assert!(other.path != part.path);
        drop((part, other));
        assert_eq!(files_in(dir.path()), 1);

        let sink: EventSink = Arc::new(|_| {});
        let cancel = CancellationToken::new();
        let part = PartFile::open(dir.path(), "a").await.unwrap();
        let (file, start) = part.resume(total).unwrap();
        assert_eq!(start, PROGRESS_STEP - PART_OVERLAP);
        // The connection ends early.
        let short = &data[start as usize..total as usize - 1000];
        assert!(copy(short, file, start, total, &cancel, &sink).is_err());
        let (file, start) = part.resume(total).unwrap();
        assert_eq!(start, total - 1000 - PART_OVERLAP);
        let rest = &data[start as usize..];
        let written = copy(rest, file, start, total, &cancel, &sink).unwrap();
        assert_eq!(written, total);
        assert_eq!(std::fs::read(&part.path).unwrap(), data);
        // Another file of the same name cannot be continued.
        assert_eq!(part.resume(total - 1).unwrap().1, 0);
    }

    #[test]
    fn removes_old_unfinished_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let old = std::time::SystemTime::now() - 2 * PART_LIFETIME;
        for (name, time) in [
            ("new.part", None),
            ("old.part", Some(old)),
            ("song.ogg", Some(old)),
        ] {
            let file = File::create(dir.path().join(name)).unwrap();
            if let Some(time) = time {
                file.set_modified(time).unwrap();
            }
        }
        remove_old_parts(dir.path());
        assert_eq!(files_in(dir.path()), 2);
        assert!(!dir.path().join("old.part").exists());
    }

    #[test]
    fn finds_known_tracks_without_spotify() {
        let job = Job {
            uri: SpotifyUri::from_uri("spotify:track:4cOdK2wGLETKBW3PvgPWqT").unwrap(),
            subdir: Some("Artist/Album".into()),
            numbered: true,
            cover_url: None,
        };
        let known = Known {
            title: "Song".into(),
            artist: "Band".into(),
            number: Some(3),
            ..Default::default()
        };
        let mut options = Options {
            format: FormatPreference::Ogg,
            quality: Quality::Best,
            write_tags: true,
            pace: None,
            existing: Some(Arc::new(|folder, base, ext, _| {
                Some(format!("{folder:?} {base}.{ext}"))
            })),
            lyrics: false,
            pattern: String::new(),
        };
        let offer = Offer::sample(1000);
        let find = |options: &Options| known.find(&job, &offer, options);
        let (folder, name) = find(&options).unwrap();
        assert_eq!(folder.as_deref(), Some("Artist/Album"));
        assert_eq!(name, "Some(\"Artist/Album\") 03. Band - Song.ogg");
        options.pattern = "{collection}/{title}".into();
        assert_eq!(find(&options).unwrap().0.as_deref(), Some("Album"));
        options.existing = None;
        assert!(find(&options).is_none());
    }

    fn sample_tags() -> TrackTags {
        TrackTags {
            title: "Title".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            album_artist: "Various".into(),
            number: Some(3),
            disc: Some(1),
            cover: Some(b"\xff\xd8\xff\xe0fake".to_vec()),
            lyrics: Some("[00:01.00]La".into()),
            year: Some(1998),
            genre: Some("Jazz".into()),
            isrc: Some("DEAB19800001".into()),
        }
    }

    #[test]
    fn tags_every_format() {
        use lofty::file::TaggedFileExt;
        use lofty::tag::Accessor;

        if Command::new("ffmpeg").arg("-version").output().is_err() {
            eprintln!("ffmpeg not found, skipping");
            return;
        }
        for ext in ["ogg", "mp3", "flac"] {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join(format!("source.{ext}"));
            let made = Command::new("ffmpeg")
                .args(["-v", "error", "-f", "lavfi", "-i", "sine=d=1"])
                .args(["-ac", "2", "-strict", "-2"])
                .args(
                    (ext == "ogg")
                        .then_some(["-c:a", "vorbis"])
                        .into_iter()
                        .flatten(),
                )
                .arg(&source)
                .status()
                .unwrap();
            assert!(made.success(), "{ext}");

            let part = PartFile::temporary(dir.path().join("x.part"));
            std::fs::rename(&source, &part.path).unwrap();
            let tagged = part.write_tags(sample_tags()).unwrap();
            drop(part);
            let part = tagged;
            let target = dir.path().join(format!("x.{ext}"));
            part.finish(&target).unwrap();

            let file = lofty::read_from_path(&target).unwrap();
            let tag = file.primary_tag().unwrap();
            assert_eq!(tag.title().as_deref(), Some("Title"), "{ext}");
            assert_eq!(tag.track(), Some(3), "{ext}");
            assert_eq!(tag.pictures().len(), 1, "{ext}");
            let lyrics = tag.get_string(&lofty::tag::ItemKey::Lyrics);
            assert_eq!(lyrics, Some("[00:01.00]La"), "{ext}");
            assert_eq!(tag.year(), Some(1998), "{ext}");
            assert_eq!(tag.genre().as_deref(), Some("Jazz"), "{ext}");
            let isrc = tag.get_string(&lofty::tag::ItemKey::Isrc);
            assert_eq!(isrc, Some("DEAB19800001"), "{ext}");
            let length = crate::tags::duration_ms(&target).unwrap();
            assert!(length.abs_diff(1000) < 200, "{ext}: {length} ms");
            assert_eq!(files_in(dir.path()), 1, "{ext}");
        }
    }

    #[test]
    fn failed_tagging_keeps_the_audio() {
        let dir = tempfile::tempdir().unwrap();
        let part = PartFile::temporary(dir.path().join("x.part"));
        std::fs::write(&part.path, b"not audio").unwrap();
        assert!(part.write_tags(sample_tags()).is_err());
        assert_eq!(std::fs::read(&part.path).unwrap(), b"not audio");
        assert_eq!(files_in(dir.path()), 1);
    }

    #[test]
    fn recognises_audio() {
        for head in [b"OggS", b"fLaC", b"ID3\x04", b"\xff\xfb\x90\x64"] {
            assert!(is_audio(head), "{head:?}");
        }
        for head in [b"\x8a\x12\x33\x01", b"\xff\x12\x33\x01", b"\0\0\0\0"] {
            assert!(!is_audio(head), "{head:?}");
        }
    }

    #[test]
    fn stops_asking_for_genres() {
        let mut genres = Genres::default();
        for n in 1..MAX_GENRE_MISSES {
            genres.set(n.to_string(), None);
        }
        assert_eq!(genres.get("new"), None);
        genres.set("jazz".into(), Some("Jazz".into()));
        for n in 0..MAX_GENRE_MISSES {
            assert_eq!(genres.get("new"), None);
            genres.set(format!("b{n}"), None);
        }
        assert_eq!(genres.get("new"), Some(None));
        assert_eq!(genres.get("jazz"), Some(Some("Jazz".into())));
    }

    #[test]
    fn stores_jobs_and_offers() {
        let json = r#"{"uri":"spotify:track:4cOdK2wGLETKBW3PvgPWqT","subdir":"A","numbered":true,"cover_url":null}"#;
        let job: Job = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&job).unwrap(), json);
        assert!(serde_json::from_str::<Job>(&json.replace("spotify:", "")).is_err());
        let offer = Offer::sample(1000);
        let copy = serde_json::to_string(&offer).unwrap();
        let copy: Offer = serde_json::from_str(&copy).unwrap();
        assert_eq!(copy.formats, offer.formats);
    }

    #[test]
    fn saves_the_cover_once() {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/cover", server.local_addr().unwrap());
        std::thread::spawn(move || {
            // Answers a single request; another one would fail.
            let (mut stream, _) = server.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let body = b"\x89PNG....";
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        });
        let dir =
            std::env::temp_dir().join(format!("spotidownloader-cover-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cache = CoverCache::default();
        assert_eq!(
            save_cover(&dir, &url, &cache).unwrap(),
            Some(dir.join("cover.png"))
        );
        // The file is there, so nothing is fetched again.
        assert_eq!(save_cover(&dir, &url, &cache).unwrap(), None);
        // The cache hands out the same bytes without asking the server again.
        assert_eq!(cache.get_or_fetch(&url).unwrap().len(), 8);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn downloads_wait_for_the_player() {
        let claims: Arc<watch::Sender<usize>> = Arc::default();
        let cancel = CancellationToken::new();
        let soon = Duration::from_secs(1);
        let claim = || {
            claims.send_modify(|claims| *claims += 1);
            KeyClaim(claims.clone())
        };
        let (first, second) = (claim(), claim());
        let wait = || tokio::time::timeout(soon, wait_for_player(&claims, &cancel));
        assert!(wait().await.is_err());
        drop(first);
        assert!(wait().await.is_err());
        drop(second);
        assert!(wait().await.unwrap().is_ok());
        let _claim = claim();
        cancel.cancel();
        assert!(matches!(wait().await, Ok(Err(Error::Cancelled))));
    }

    #[tokio::test]
    async fn stopping_ends_a_wait() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        // Would otherwise sit for the whole minute.
        assert!(sleep_or_cancel(Duration::from_secs(60), &cancel)
            .await
            .is_err());
        let cancel = CancellationToken::new();
        assert!(sleep_or_cancel(Duration::from_millis(1), &cancel)
            .await
            .is_ok());
    }
}
