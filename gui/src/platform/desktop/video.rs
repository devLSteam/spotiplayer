//! Decodes the short videos of songs: H.264 in an MP4 file.

use std::collections::VecDeque;
use std::ops::Range;
use std::path::Path;
use std::time::Duration;

use openh264::decoder::{DecodeOptions, DecodedYUV, Decoder, Flush};
use openh264::formats::YUVSource;
use slint::{Rgb8Pixel, SharedPixelBuffer};

use crate::canvas::{Pictures, GAP};

/// Begins each part of what the decoder gets.
const START: [u8; 4] = [0, 0, 0, 1];

pub struct Video {
    film: Film,
    bytes: Vec<u8>,
    /// The pictures are at most that wide.
    most: u32,
    decoder: Decoder,
    /// The next one to decode.
    sample: usize,
    /// How many came out since the start.
    decoded: usize,
    last: Option<Duration>,
    ready: VecDeque<(SharedPixelBuffer<Rgb8Pixel>, Duration)>,
}

pub fn open(file: &Path, most: u32) -> Result<Video, String> {
    let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
    let film = Film::read(&bytes).ok_or("this is no video that can be shown")?;
    Ok(Video {
        film,
        bytes,
        most,
        decoder: Decoder::new().map_err(|e| e.to_string())?,
        sample: 0,
        decoded: 0,
        last: None,
        ready: VecDeque::new(),
    })
}

impl Pictures for Video {
    fn next(&mut self) -> Option<(SharedPixelBuffer<Rgb8Pixel>, Duration)> {
        loop {
            if let Some(ready) = self.ready.pop_front() {
                return Some(ready);
            }
            let Some(place) = self.film.samples.get(self.sample).cloned() else {
                let rest = self.decoder.flush_remaining();
                for picture in rest.unwrap_or_default() {
                    let time = self.film.times.get(self.decoded).copied();
                    self.decoded += 1;
                    take(&picture, time, self.most, &mut self.last, &mut self.ready);
                }
                // Without any picture it would go on without an end.
                self.last?;
                (self.sample, self.decoded, self.last) = (0, 0, None);
                self.decoder = Decoder::new().ok()?;
                continue;
            };
            let mut data = Vec::new();
            if self.sample == 0 {
                data.extend_from_slice(&self.film.parameters);
            }
            self.sample += 1;
            self.film.unpack(&self.bytes[place], &mut data);
            let wait = DecodeOptions::new().flush_after_decode(Flush::NoFlush);
            match self.decoder.decode_with_options(&data, wait) {
                Ok(Some(picture)) => {
                    let time = self.film.times.get(self.decoded).copied();
                    self.decoded += 1;
                    take(&picture, time, self.most, &mut self.last, &mut self.ready);
                }
                Ok(None) => {}
                Err(e) => log::debug!("a picture is missing: {e}"),
            }
        }
    }
}

/// Keeps a picture unless it comes too soon after the last one.
fn take(
    picture: &DecodedYUV,
    time: Option<Duration>,
    most: u32,
    last: &mut Option<Duration>,
    ready: &mut VecDeque<(SharedPixelBuffer<Rgb8Pixel>, Duration)>,
) {
    let Some(time) = time else { return };
    if last.is_none_or(|last| time.saturating_sub(last) >= GAP) {
        *last = Some(time);
        ready.push_back((convert(picture, most), time));
    }
}

/// Scales it down and turns it into red, green and blue, as in BT.709.
fn convert(picture: &DecodedYUV, most: u32) -> SharedPixelBuffer<Rgb8Pixel> {
    let (full_width, full_height) = picture.dimensions();
    let width = (most as usize).min(full_width).max(1);
    let height = (full_height * width / full_width.max(1)).max(1);
    let (luma_row, blue_row, red_row) = picture.strides();
    let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(width as u32, height as u32);
    let rows = pixels.make_mut_slice().chunks_exact_mut(width);
    for (y, row) in rows.enumerate() {
        let y = y * full_height / height;
        let luma = &picture.y()[y * luma_row..];
        let blue = &picture.u()[y / 2 * blue_row..];
        let red = &picture.v()[y / 2 * red_row..];
        for (x, pixel) in row.iter_mut().enumerate() {
            let x = x * full_width / width;
            // In 1024ths.
            let l = 1192 * (i32::from(luma[x]) - 16);
            let u = i32::from(blue[x / 2]) - 128;
            let v = i32::from(red[x / 2]) - 128;
            let part = |value: i32| (value >> 10).clamp(0, 255) as u8;
            pixel.r = part(l + 1836 * v);
            pixel.g = part(l - 218 * u - 546 * v);
            pixel.b = part(l + 2163 * u);
        }
    }
    pixels
}

/// What an MP4 file says about its video.
struct Film {
    /// What the decoder has to know first.
    parameters: Vec<u8>,
    /// How many bytes tell the length of a part.
    length_bytes: usize,
    /// Where the pictures are, in the order to decode them.
    samples: Vec<Range<usize>>,
    /// When to show them, in the order to show them.
    times: Vec<Duration>,
}

fn number(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .fold(0, |all, byte| (all << 8) | usize::from(*byte))
}

/// Four bytes at this place.
fn word(bytes: &[u8], at: usize) -> Option<usize> {
    Some(number(bytes.get(at..at.checked_add(4)?)?))
}

/// The boxes in a box, with their names.
fn boxes(mut bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let (mut size, mut head) = (word(bytes, 0)?, 8);
        let name = bytes.get(4..8)?;
        match size {
            0 => size = bytes.len(),
            1 => (size, head) = (number(bytes.get(8..16)?), 16),
            _ => {}
        }
        let content = bytes.get(head..size)?;
        bytes = &bytes[size..];
        Some((name, content))
    })
}

fn find<'a>(bytes: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter().try_fold(bytes, |bytes, wanted| {
        let mut boxes = boxes(bytes);
        boxes
            .find(|(name, _)| name == wanted)
            .map(|(_, found)| found)
    })
}

/// The rows of a table with so many numbers in each. Version and flags come
/// first, then how many rows there are.
fn table(bytes: &[u8], columns: usize) -> Option<impl Iterator<Item = Vec<usize>> + '_> {
    let numbers = bytes.get(8..)?.as_chunks::<4>().0;
    let rows = numbers.chunks_exact(columns).take(word(bytes, 4)?);
    Some(rows.map(|row| row.iter().map(|bytes| number(bytes)).collect()))
}

impl Film {
    fn read(bytes: &[u8]) -> Option<Self> {
        let movie = find(bytes, &[b"moov"])?;
        let mut tracks = boxes(movie).filter(|(name, _)| name == b"trak");
        tracks.find_map(|(_, track)| Self::read_track(bytes, track))
    }

    fn read_track(bytes: &[u8], track: &[u8]) -> Option<Self> {
        let media = find(track, &[b"mdia"])?;
        // How long a second is there. Later versions have longer dates.
        let head = find(media, &[b"mdhd"])?;
        let second = word(head, if head.first() == Some(&1) { 20 } else { 12 })?;
        let list = find(media, &[b"minf", b"stbl"])?;
        // One description, whose own boxes follow 78 bytes of others.
        let kind = find(list, &[b"stsd"])?.get(8..)?;
        let kind = find(kind, &[b"avc1"]).or_else(|| find(kind, &[b"avc3"]))?;
        let setup = find(kind.get(78..)?, &[b"avcC"])?;
        let (parameters, length_bytes) = read_setup(setup)?;
        let samples = places(list, bytes.len())?;
        let times = times(list, second.max(1), samples.len())?;
        (!samples.is_empty()).then_some(Self {
            parameters,
            length_bytes,
            samples,
            times,
        })
    }

    /// Replaces the lengths in front of the parts by what the decoder expects.
    fn unpack(&self, mut sample: &[u8], out: &mut Vec<u8>) {
        while let Some((length, rest)) = sample.split_at_checked(self.length_bytes) {
            let Some((part, rest)) = rest.split_at_checked(number(length)) else {
                return;
            };
            out.extend(START);
            out.extend_from_slice(part);
            sample = rest;
        }
    }
}

fn read_setup(setup: &[u8]) -> Option<(Vec<u8>, usize)> {
    let length_bytes = usize::from(setup.get(4)? & 3) + 1;
    let mut parameters = Vec::new();
    let mut at = 5;
    // First those of the sequence, then those of the pictures.
    for mask in [31, 255] {
        let count = setup.get(at)? & mask;
        at += 1;
        for _ in 0..count {
            let length = number(setup.get(at..at + 2)?);
            at += 2;
            parameters.extend(START);
            parameters.extend_from_slice(setup.get(at..at + length)?);
            at += length;
        }
    }
    Some((parameters, length_bytes))
}

/// Where each picture is in the file.
fn places(list: &[u8], end: usize) -> Option<Vec<Range<usize>>> {
    let sizes = find(list, &[b"stsz"])?;
    let (same, count) = (word(sizes, 4)?, word(sizes, 8)?);
    // Each needs some room.
    let count = count.min(end);
    let size = |index: usize| match same {
        0 => word(sizes, 12 + index * 4),
        same => Some(same),
    };
    let chunks: Vec<usize> = match find(list, &[b"stco"]) {
        Some(chunks) => table(chunks, 1)?.map(|row| row[0]).collect(),
        None => table(find(list, &[b"co64"])?, 2)?
            .map(|row| (row[0] << 32) | row[1])
            .collect(),
    };
    // From which chunk on there are how many in each.
    let runs: Vec<Vec<usize>> = table(find(list, &[b"stsc"])?, 3)?.collect();
    let mut places = Vec::new();
    for (chunk, start) in chunks.into_iter().enumerate() {
        let run = runs.iter().rev().find(|run| run[0] <= chunk + 1)?;
        let mut at = start;
        for _ in 0..run[1] {
            if places.len() == count {
                return Some(places);
            }
            let next = at.checked_add(size(places.len())?)?;
            if next > end {
                return None;
            }
            places.push(at..next);
            at = next;
        }
    }
    Some(places)
}

/// When to show the pictures, beginning with 0.
fn times(list: &[u8], second: usize, count: usize) -> Option<Vec<Duration>> {
    let lengths = table(find(list, &[b"stts"])?, 2)?;
    let lengths = lengths.flat_map(|row| std::iter::repeat_n(row[1], row[0].min(count)));
    // How much later than decoded, which may be negative.
    let mut shifts: Vec<i32> = Vec::new();
    if let Some(later) = find(list, &[b"ctts"]) {
        let rows = table(later, 2)?;
        shifts.extend(
            rows.flat_map(|row| std::iter::repeat_n(row[1] as u32 as i32, row[0].min(count)))
                .take(count),
        );
    }
    let mut decoded = 0;
    let mut times: Vec<i64> = lengths
        .take(count)
        .enumerate()
        .map(|(index, length)| {
            let time = decoded + i64::from(shifts.get(index).copied().unwrap_or(0));
            decoded += length as i64;
            time
        })
        .collect();
    times.sort_unstable();
    let first = times.first().copied().unwrap_or(0);
    let times = times.into_iter().map(|time| (time - first) as u64);
    let second = second as u64;
    Some(
        times
            .map(|time| Duration::from_micros(time.saturating_mul(1_000_000) / second))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// 20 pictures in 2 seconds, each brighter than the last, which are not
    /// stored in this order.
    const FILM: &[u8] = include_bytes!("brighter.mp4");

    fn video(bytes: &[u8]) -> Result<Video, String> {
        // Tests run at the same time.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("spotiplayer-video-{}-{number}", std::process::id());
        let file = std::env::temp_dir().join(name);
        std::fs::write(&file, bytes).unwrap();
        let video = open(&file, 32);
        std::fs::remove_file(file).unwrap();
        video
    }

    #[test]
    fn shows_all_pictures_in_order_and_starts_over() {
        let mut video = video(FILM).unwrap();
        for _ in 0..2 {
            let mut last = -1;
            for number in 0..20 {
                let (pixels, time) = video.next().unwrap();
                assert_eq!((pixels.width(), pixels.height()), (32, 64));
                assert_eq!(time, Duration::from_millis(number * 100));
                let pixel = pixels.as_slice()[1000];
                assert!(pixel.r.abs_diff(pixel.b) < 4);
                // A tenth of the scale, as white is 235.
                let bright = i32::from(pixel.g);
                assert!(bright > last, "{bright} after {last}");
                assert!((bright - number as i32 * 1192 / 1024 * 10).abs() < 40);
                last = bright;
            }
        }
    }

    #[test]
    fn survives_broken_files() {
        for end in (0..FILM.len()).step_by(7) {
            if let Ok(mut video) = video(&FILM[..end]) {
                let _ = video.next();
            }
        }
        let mut bytes = FILM.to_vec();
        for at in (0..bytes.len()).step_by(3) {
            let old = std::mem::replace(&mut bytes[at], 255);
            if let Ok(mut video) = video(&bytes) {
                let _ = video.next();
            }
            bytes[at] = old;
        }
    }
}
