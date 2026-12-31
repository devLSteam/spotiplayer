//! Plays downloads, and tones for the demo.

use std::collections::VecDeque;
use std::fs::File;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use rodio::Source;

use crate::machine::News;
use crate::speaker::Speaker;

/// How long before the end the next track is prepared.
pub(crate) const NEAR_END_MS: u32 = 20_000;

pub enum Media {
    File(File),
    /// A made-up melody, different for each number.
    Tone {
        seed: u32,
        duration_ms: u32,
    },
}

/// Fails with [`BLOCKED`] if trying the next one makes no sense.
type OpenFile = dyn Fn(&str, Wanted) -> std::io::Result<Media> + Send + Sync;
/// False once the user has gone on, so that loading can end early.
pub type Wanted<'a> = &'a dyn Fn() -> bool;
/// Finds the media for the `file` of an item. May block.
pub type Open = Arc<OpenFile>;
pub const BLOCKED: std::io::ErrorKind = std::io::ErrorKind::ConnectionRefused;
/// Takes the address of the item and what happened.
pub type Report = Arc<dyn Fn(&str, News) + Send + Sync>;

enum Order {
    Load {
        uri: String,
        file: String,
        duration_ms: u32,
        position_ms: u32,
        number: u64,
    },
    Play,
    Pause,
    Seek(u32),
    Stop,
}

pub struct Files {
    orders: Sender<Order>,
    /// The number of the last load, higher once it is not wanted any more.
    last: Arc<AtomicU64>,
}

impl Files {
    pub fn new(speaker: Arc<Speaker>, open: Open, report: Report) -> Self {
        let (sender, orders) = channel();
        let last = Arc::new(AtomicU64::new(0));
        let latest = last.clone();
        std::thread::Builder::new()
            .name("files".into())
            .spawn(move || run(&speaker, &open, &report, &orders, &latest))
            .expect("cannot start the thread for files");
        Self {
            orders: sender,
            last,
        }
    }

    pub fn load(&self, uri: String, file: String, duration_ms: u32, position_ms: u32) {
        let number = self.last.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.orders.send(Order::Load {
            uri,
            file,
            duration_ms,
            position_ms,
            number,
        });
    }

    pub fn play(&self) {
        let _ = self.orders.send(Order::Play);
    }

    pub fn pause(&self) {
        let _ = self.orders.send(Order::Pause);
    }

    pub fn seek(&self, position_ms: u32) {
        let _ = self.orders.send(Order::Seek(position_ms));
    }

    pub fn stop(&self) {
        self.last.fetch_add(1, Ordering::Relaxed);
        let _ = self.orders.send(Order::Stop);
    }
}

struct Track {
    uri: String,
    source: Box<dyn Source + Send>,
    duration_ms: u32,
    /// Frames read since the start of the track.
    frames: u64,
    near_end: bool,
}

impl Track {
    fn position_ms(&self) -> u32 {
        (self.frames * 1000 / u64::from(self.source.sample_rate().max(1))) as u32
    }

    fn seek(&mut self, position_ms: u32) {
        let place = Duration::from_millis(position_ms.into());
        match self.source.try_seek(place) {
            Ok(()) => {
                self.frames = u64::from(position_ms) * u64::from(self.source.sample_rate()) / 1000;
                self.near_end = false;
            }
            Err(e) => log::warn!("cannot seek in {}: {e}", self.uri),
        }
    }

    /// The next few milliseconds in stereo. Empty at the end.
    fn read(&mut self, out: &mut Vec<f32>) {
        out.clear();
        let channels = usize::from(self.source.channels());
        for _ in 0..1024 {
            let Some(left) = self.source.next() else {
                return;
            };
            let right = if channels > 1 {
                self.source.next().unwrap_or(left)
            } else {
                left
            };
            (2..channels).for_each(|_| {
                self.source.next();
            });
            out.extend([left, right]);
            self.frames += 1;
        }
    }
}

fn open_source(open: &Open, file: &str, wanted: Wanted) -> std::io::Result<Box<dyn Source + Send>> {
    Ok(match open(file, wanted)? {
        Media::File(file) => {
            let size = file.metadata()?.len();
            let decoder = rodio::Decoder::builder()
                .with_data(std::io::BufReader::new(file))
                // Without it, going back is not possible.
                .with_byte_len(size)
                .with_seekable(true)
                .build();
            Box::new(decoder.map_err(std::io::Error::other)?)
        }
        Media::Tone { seed, duration_ms } => Box::new(Tone::new(seed, duration_ms)),
    })
}

fn run(
    speaker: &Speaker,
    open: &Open,
    report: &Report,
    orders: &Receiver<Order>,
    last: &AtomicU64,
) {
    let mut track: Option<Track> = None;
    let mut playing = false;
    let mut waiting = VecDeque::new();
    let mut samples = Vec::with_capacity(2048);
    loop {
        // Without anything to play, this sleeps until there is an order.
        let order = if let Some(order) = waiting.pop_front() {
            Some(order)
        } else if playing && track.is_some() {
            match orders.try_recv() {
                Ok(order) => Some(order),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return,
            }
        } else {
            match orders.recv() {
                Ok(order) => Some(order),
                Err(_) => return,
            }
        };
        if matches!(order, Some(Order::Load { .. })) {
            // Opening one may take a while. If the user has gone on to others
            // in the meantime, only the last one counts.
            waiting.extend(orders.try_iter());
            let ends = |order: &Order| matches!(order, Order::Load { .. } | Order::Stop);
            if let Some(last) = waiting.iter().rposition(ends) {
                waiting.drain(..last);
                continue;
            }
        }
        match order {
            Some(Order::Load {
                uri,
                file,
                duration_ms,
                position_ms,
                number,
            }) => match open_source(open, &file, &|| last.load(Ordering::Relaxed) == number) {
                Ok(source) => {
                    let mut new = Track {
                        uri,
                        source,
                        duration_ms,
                        frames: 0,
                        near_end: false,
                    };
                    if position_ms > 0 {
                        new.seek(position_ms);
                    }
                    speaker.open();
                    playing = true;
                    report(&new.uri, News::Playing(new.position_ms()));
                    track = Some(new);
                }
                Err(_) if last.load(Ordering::Relaxed) != number => track = None,
                Err(e) => {
                    log::warn!("cannot play the download of {uri}: {e}");
                    track = None;
                    let news = match e.kind() {
                        BLOCKED => News::Broken(e.to_string()),
                        _ => News::Unavailable,
                    };
                    report(&uri, news);
                }
            },
            Some(Order::Play) => {
                if let Some(track) = &track {
                    speaker.open();
                    playing = true;
                    report(&track.uri, News::Playing(track.position_ms()));
                }
            }
            Some(Order::Pause) => {
                playing = false;
                if let Some(track) = &track {
                    report(&track.uri, News::Paused(track.position_ms()));
                }
            }
            Some(Order::Seek(position)) => {
                if let Some(track) = &mut track {
                    track.seek(position);
                    report(&track.uri, News::Seeked(track.position_ms()));
                }
            }
            Some(Order::Stop) => {
                playing = false;
                track = None;
            }
            None => {
                let Some(current) = &mut track else { continue };
                current.read(&mut samples);
                if samples.is_empty() {
                    let uri = std::mem::take(&mut current.uri);
                    track = None;
                    report(&uri, News::Ended);
                    continue;
                }
                if !speaker.write(&samples, current.source.sample_rate()) {
                    playing = false;
                    report(&current.uri, News::Broken("No sound output".into()));
                    continue;
                }
                let left = current.duration_ms.saturating_sub(current.position_ms());
                if !current.near_end && left < NEAR_END_MS {
                    current.near_end = true;
                    report(&current.uri, News::NearEnd);
                }
            }
        }
    }
}

/// A quiet melody of five notes.
struct Tone {
    seed: u32,
    frame: u64,
    frames: u64,
}

const TONE_RATE: u32 = 44_100;

impl Tone {
    fn new(seed: u32, duration_ms: u32) -> Self {
        Self {
            seed,
            frame: 0,
            frames: u64::from(duration_ms) * u64::from(TONE_RATE) / 1000,
        }
    }
}

impl Iterator for Tone {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.frame >= self.frames {
            return None;
        }
        const NOTES: [f32; 5] = [1.0, 1.125, 1.25, 1.5, 1.6667];
        let beat = self.frame / u64::from(TONE_RATE / 3);
        let note = (beat * u64::from(self.seed % 4 + 1) + u64::from(self.seed)) % 5;
        let since = (self.frame % u64::from(TONE_RATE / 3)) as f32 / TONE_RATE as f32;
        let frequency = 220.0 * NOTES[note as usize];
        self.frame += 1;
        // Struck like a bell, so there is no crackle between the notes.
        let strength = (since * 200.0).min(1.0) * (-since * 9.0).exp() * 0.2;
        Some((since * frequency * std::f32::consts::TAU).sin() * strength)
    }
}

impl Source for Tone {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        1
    }

    fn sample_rate(&self) -> u32 {
        TONE_RATE
    }

    fn total_duration(&self) -> Option<Duration> {
        Some(Duration::from_millis(
            self.frames * 1000 / u64::from(TONE_RATE),
        ))
    }

    fn try_seek(&mut self, place: Duration) -> Result<(), rodio::source::SeekError> {
        self.frame = place.as_millis() as u64 * u64::from(TONE_RATE) / 1000;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tones_have_the_length_and_can_seek() {
        let mut track = Track {
            uri: String::new(),
            source: Box::new(Tone::new(3, 1000)),
            duration_ms: 1000,
            frames: 0,
            near_end: false,
        };
        let mut samples = Vec::new();
        track.read(&mut samples);
        assert_eq!(samples.len(), 2048);
        assert!(samples.iter().all(|s| s.abs() < 0.3));
        track.seek(990);
        assert_eq!(track.position_ms(), 990);
        track.read(&mut samples);
        assert_eq!(samples.len(), 2 * 441);
        track.read(&mut samples);
        assert!(samples.is_empty());
    }
}
