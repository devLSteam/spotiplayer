use std::io::Read;
use std::path::Path;

use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag, TagExt};

pub(crate) struct TrackTags {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub number: Option<u32>,
    pub disc: Option<u32>,
    pub cover: Option<Vec<u8>>,
    pub lyrics: Option<String>,
    pub year: Option<i32>,
    pub genre: Option<String>,
    pub isrc: Option<String>,
}

/// Length of an audio file; `None` if it cannot be read.
pub(crate) fn duration_ms(path: &Path) -> Option<u64> {
    if let Some(length) = mp4_duration_ms(path) {
        return Some(length);
    }
    let file = Probe::open(path)
        .ok()?
        .guess_file_type()
        .ok()?
        .read()
        .ok()?;
    u64::try_from(file.properties().duration().as_millis()).ok()
}

/// Length as the head of an MP4 file tells. If the file comes in pieces, there
/// is no other place for it.
fn mp4_duration_ms(path: &Path) -> Option<u64> {
    let mut head = Vec::new();
    let file = std::fs::File::open(path).ok()?;
    file.take(4096).read_to_end(&mut head).ok()?;
    if head.get(4..8) != Some(b"ftyp") {
        return None;
    }
    let start = head.windows(4).position(|name| name == b"mvhd")? + 4;
    // Version 0, with two times before it.
    let number = |at: usize| {
        let bytes = head.get(start + at..start + at + 4)?;
        Some(u64::from(u32::from_be_bytes(bytes.try_into().ok()?)))
    };
    let (scale, length) = (number(12)?, number(16)?);
    (head.get(start) == Some(&0) && scale > 0).then(|| length * 1000 / scale)
}

/// Writes the tags in place. The container is detected from the content, as
/// the file still carries its temporary name.
pub(crate) fn write(path: &Path, tags: TrackTags) -> Result<(), lofty::error::LoftyError> {
    let file = Probe::open(path)?.guess_file_type()?.read()?;
    let mut tag = Tag::new(file.primary_tag_type());
    tag.set_title(tags.title);
    tag.set_artist(tags.artist);
    if !tags.album.is_empty() {
        tag.set_album(tags.album);
    }
    if !tags.album_artist.is_empty() {
        tag.insert_text(ItemKey::AlbumArtist, tags.album_artist);
    }
    if let Some(number) = tags.number {
        tag.set_track(number);
    }
    if let Some(disc) = tags.disc {
        tag.set_disk(disc);
    }
    if let Some(year) = tags.year {
        tag.insert_text(ItemKey::RecordingDate, format!("{year:04}"));
    }
    if let Some(genre) = tags.genre {
        tag.set_genre(genre);
    }
    if let Some(isrc) = tags.isrc {
        tag.insert_text(ItemKey::Isrc, isrc);
    }
    if let Some(lyrics) = tags.lyrics {
        tag.insert_text(ItemKey::Lyrics, lyrics);
    }
    if let Some(cover) = tags.cover {
        let mime = if cover.starts_with(b"\x89PNG") {
            MimeType::Png
        } else {
            MimeType::Jpeg
        };
        tag.push_picture(Picture::new_unchecked(
            PictureType::CoverFront,
            Some(mime),
            None,
            cover,
        ));
    }
    tag.save_to_path(path, WriteOptions::default())
}
