//! Keeps songs as files, with the same names as the ones from Spotify.

use std::sync::Arc;
use std::time::Instant;

use super::*;
use crate::download::{save_cover, CoverCache, PARTS_DIR};
use crate::naming::unique_path;
use crate::tags::{self, TrackTags};
use crate::{CancellationToken, Event, EventSink, Options, Saved};

const EXTENSION: &str = "m4a";

/// Downloads one job below `output_dir`. Blocks.
pub fn download(
    job: &Job,
    output_dir: &Path,
    options: &Options,
    covers: &CoverCache,
    cancel: &CancellationToken,
    events: &EventSink,
) -> Result<Saved> {
    let uri = job.uri.to_uri();
    let id = track_id(&uri).ok_or_else(|| Error::Unsupported(format!("not a song: {uri}")))?;
    let details = details(job)?;
    let known = &details.known;
    let (folder, base) = known.target(job, &options.pattern);
    let dir = match &folder {
        Some(folder) => output_dir.join(folder),
        None => output_dir.to_path_buf(),
    };
    let started = |file_name: String, existing: bool| Event::Started {
        title: known.title.clone(),
        artist: known.artist.clone(),
        album: known.album.clone(),
        duration_ms: details.duration_ms,
        cover_url: details.cover_url.clone(),
        file_name,
        // There is only one.
        is_fallback: false,
        existing,
    };
    let earlier = options
        .existing
        .as_ref()
        .and_then(|lookup| lookup(folder.as_deref(), &base, EXTENSION, details.duration_ms));
    if let Some(name) = earlier {
        events(started(name.clone(), true));
        return Ok(Saved {
            path: dir.join(name),
            folder,
            existing: true,
            lyrics: None,
        });
    }
    std::fs::create_dir_all(&dir)?;
    if let Some(url) = job
        .cover_url
        .as_ref()
        .filter(|_| options.pattern.trim().is_empty())
    {
        match save_cover(&dir, url, covers) {
            Ok(Some(path)) => events(Event::CoverSaved {
                path,
                folder: folder.clone(),
            }),
            Ok(None) => {}
            Err(e) => events(Event::Warning(format!("could not save the cover: {e}"))),
        }
    }
    events(started(format!("{base}.{EXTENSION}"), false));

    let parts = output_dir.join(PARTS_DIR);
    std::fs::create_dir_all(&parts)?;
    let part = parts.join(format!("{id}.{EXTENSION}"));
    let begun = Instant::now();
    let load = || {
        load(id, &part, |written, total| {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            events(Event::Progress {
                written,
                total,
                resumed: 0,
                elapsed_ms: begun.elapsed().as_millis() as u64,
            });
            Ok(())
        })
    };
    let finish = |written: u64| {
        if options.write_tags {
            let cover = details.cover_url.as_ref();
            let cover = cover.and_then(|url| covers.get_or_fetch(url).ok());
            let tags = TrackTags {
                title: known.title.clone(),
                artist: known.artist.clone(),
                album: known.album.clone(),
                album_artist: known.album_artist.clone(),
                number: known.number,
                disc: known.disc,
                cover: cover.map(|bytes: Arc<Vec<u8>>| bytes.to_vec()),
                lyrics: None,
                year: None,
                genre: None,
                isrc: None,
            };
            if let Err(e) = tags::write(&part, tags) {
                events(Event::Warning(format!("could not write the tags: {e}")));
            }
        }
        let path = unique_path(&dir, &base, EXTENSION);
        std::fs::rename(&part, &path)?;
        events(Event::Finished {
            path: path.clone(),
            written,
        });
        Ok(path)
    };
    let done = load().and_then(finish);
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    // Only works when nothing else is unfinished.
    let _ = std::fs::remove_dir(&parts);
    Ok(Saved {
        path: done?,
        folder,
        existing: false,
        lyrics: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "asks YouTube Music"]
    fn works_with_the_real_thing() {
        let album = &search("daft punk discovery").unwrap().albums[0];
        let list = resolve(&album.uri).unwrap();
        let job = &list.jobs[0];
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path().to_path_buf();
        let options = Options {
            write_tags: true,
            existing: Some(Arc::new(move |inside, base, ext, length| {
                let dir = dir.join(inside.unwrap_or_default());
                crate::naming::find_existing(&dir, base, ext, length)
            })),
            format: crate::FormatPreference::Best,
            quality: crate::Quality::Best,
            pace: None,
            lyrics: false,
            pattern: String::new(),
        };
        let events: EventSink = Arc::new(|event| {
            assert!(!matches!(event, Event::Warning(_)), "{event:?}");
        });
        let (covers, cancel) = (CoverCache::default(), CancellationToken::new());
        let load = || download(job, folder.path(), &options, &covers, &cancel, &events);
        let saved = load().unwrap();
        assert!(!saved.existing && saved.folder.is_some());
        assert!(std::fs::metadata(&saved.path).unwrap().len() > 1_000_000);
        let length = tags::duration_ms(&saved.path).unwrap();
        assert!(length > 300_000, "{length}");
        assert!(load().unwrap().existing, "found again");
    }
}
