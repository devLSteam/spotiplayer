//! Lists of things to open whose covers are loaded once they are shown, and
//! forgotten when others need the space.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::time::Duration;

use slint::{Image, Model, ModelNotify, ModelTracker, SharedString};
use spotiplayer_core::browse;

use crate::artwork::Artwork;
use crate::Entry;

/// Sizes in pixels, for the density of common phones.
pub const ROW: u32 = 168;
pub const CARD: u32 = 400;
pub const WIDE: u32 = 800;

const MAX_BYTES: usize = 24 * 1024 * 1024;
const PARALLEL: usize = 4;
/// Older requests are for rows that have scrolled away.
const MAX_WAITING: usize = 48;
/// Collects the requests of a frame, so the newest go first.
const DELAY: Duration = Duration::from_millis(40);

type Key = (String, u32);
type Load = Rc<dyn Fn(String, u32)>;

struct Kept {
    image: Image,
    bytes: usize,
    used: u64,
}

#[derive(Default)]
struct Covers {
    images: HashMap<Key, Kept>,
    bytes: usize,
    clock: u64,
    waiting: Vec<Key>,
    running: HashSet<Key>,
    failed: HashSet<Key>,
    models: Vec<Weak<EntryModel>>,
    load: Option<Load>,
    scheduled: bool,
}

thread_local! {
    static COVERS: RefCell<Covers> = RefCell::default();
}

/// How to load a cover; the answer goes to [`loaded`].
pub fn on_load(load: impl Fn(String, u32) + 'static) {
    COVERS.with_borrow_mut(|covers| covers.load = Some(Rc::new(load)));
}

/// Tries again what did not work, such as without a connection.
pub fn retry() {
    COVERS.with_borrow_mut(|covers| covers.failed.clear());
}

impl Covers {
    fn get(&mut self, key: Key) -> Option<Image> {
        self.clock += 1;
        if let Some(kept) = self.images.get_mut(&key) {
            kept.used = self.clock;
            return Some(kept.image.clone());
        }
        if self.running.contains(&key) || self.failed.contains(&key) {
            return None;
        }
        self.waiting.retain(|waiting| *waiting != key);
        self.waiting.push(key);
        if self.waiting.len() > MAX_WAITING {
            self.waiting.remove(0);
        }
        if !self.scheduled {
            self.scheduled = true;
            slint::Timer::single_shot(DELAY, pump);
        }
        None
    }

    fn keep(&mut self, key: Key, image: Image) {
        let size = image.size();
        let bytes = size.width as usize * size.height as usize * 3;
        self.clock += 1;
        self.bytes += bytes;
        let used = self.clock;
        self.images.insert(key, Kept { image, bytes, used });
        while self.bytes > MAX_BYTES {
            let oldest = self.images.iter().min_by_key(|(_, kept)| kept.used);
            let Some(oldest) = oldest.map(|(key, _)| key.clone()) else {
                break;
            };
            if let Some(gone) = self.images.remove(&oldest) {
                self.bytes -= gone.bytes;
            }
        }
    }
}

fn pump() {
    let (load, next) = COVERS.with_borrow_mut(|covers| {
        covers.scheduled = false;
        let mut next = Vec::new();
        while covers.running.len() < PARALLEL {
            let Some(key) = covers.waiting.pop() else {
                break;
            };
            covers.running.insert(key.clone());
            next.push(key);
        }
        (covers.load.clone(), next)
    });
    if let Some(load) = load {
        next.into_iter().for_each(|(url, size)| load(url, size));
    }
}

pub fn loaded(url: String, size: u32, art: Option<Artwork>) {
    let key = (url, size);
    let models: Vec<Rc<EntryModel>> = COVERS.with_borrow_mut(|covers| {
        covers.running.remove(&key);
        match art {
            Some(art) => covers.keep(key.clone(), Image::from_rgb8(art.pixels)),
            None => {
                covers.failed.insert(key.clone());
            }
        }
        covers.models.retain(|model| model.strong_count() > 0);
        covers.models.iter().filter_map(Weak::upgrade).collect()
    });
    for model in models.iter().filter(|model| model.size == key.1) {
        model.cover_loaded(&key.0);
    }
    crate::platform::tidy_soon();
    pump();
}

/// A row of a list with what the app knows about it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub entry: browse::Entry,
    /// In the library of this app, or 0.
    pub id: i32,
    pub note: String,
    pub saved: bool,
    pub busy: bool,
    pub progress: f32,
}

pub struct EntryModel {
    rows: RefCell<Vec<Row>>,
    size: u32,
    notify: ModelNotify,
}

impl EntryModel {
    pub fn new(size: u32) -> Rc<Self> {
        let model = Rc::new(Self {
            rows: RefCell::default(),
            size,
            notify: ModelNotify::default(),
        });
        COVERS.with_borrow_mut(|covers| {
            covers.models.retain(|model| model.strong_count() > 0);
            covers.models.push(Rc::downgrade(&model));
        });
        model
    }

    /// Only touches what is different.
    pub fn set(&self, rows: Vec<Row>) {
        let old = self.rows.replace(rows);
        let changed: Option<Vec<usize>> = {
            let new = self.rows.borrow();
            (new.len() == old.len()).then(|| {
                let pairs = old.iter().zip(new.iter()).enumerate();
                pairs
                    .filter(|(_, (a, b))| a != b)
                    .map(|(row, _)| row)
                    .collect()
            })
        };
        match changed {
            Some(rows) => rows
                .into_iter()
                .for_each(|row| self.notify.row_changed(row)),
            None => self.notify.reset(),
        }
    }

    pub fn rows(&self) -> Vec<Row> {
        self.rows.borrow().clone()
    }

    fn cover_loaded(&self, url: &str) {
        let rows: Vec<usize> = {
            let rows = self.rows.borrow();
            let same = |row: &Row| row.entry.cover_url.as_deref() == Some(url);
            let rows = rows.iter().enumerate().filter(|(_, row)| same(row));
            rows.map(|(index, _)| index).collect()
        };
        rows.into_iter()
            .for_each(|row| self.notify.row_changed(row));
    }
}

impl Model for EntryModel {
    type Data = Entry;

    fn row_count(&self) -> usize {
        self.rows.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<Entry> {
        let rows = self.rows.borrow();
        let row = rows.get(row)?;
        let cover = row
            .entry
            .cover_url
            .clone()
            .and_then(|url| COVERS.with_borrow_mut(|covers| covers.get((url, self.size))));
        let liked = row.entry.uri == spotiplayer_core::uri::LIKED_SONGS;
        Some(Entry {
            uri: row.entry.uri.as_str().into(),
            id: row.id,
            kind: if liked {
                "Liked".into()
            } else {
                row.entry.kind.name().into()
            },
            title: row.entry.title.as_str().into(),
            subtitle: SharedString::from(row.note.as_str()),
            cover: cover.unwrap_or_default(),
            saved: row.saved,
            busy: row.busy,
            progress: row.progress,
            pinned: crate::marks::is(crate::marks::Mark::Pinned, &row.entry.uri),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::{Rgb8Pixel, SharedPixelBuffer};

    fn key(n: usize) -> Key {
        (n.to_string(), ROW)
    }

    fn image(side: u32) -> Image {
        Image::from_rgb8(SharedPixelBuffer::<Rgb8Pixel>::new(side, side))
    }

    #[test]
    fn keeps_what_was_used_last() {
        let mut covers = Covers::default();
        // Three megabytes each.
        (0..8).for_each(|n| covers.keep(key(n), image(1000)));
        assert!(covers.get(key(0)).is_some());
        covers.keep(key(8), image(1000));
        assert!(covers.bytes <= MAX_BYTES);
        assert!(covers.images.contains_key(&key(0)));
        assert!(!covers.images.contains_key(&key(1)));
    }

    #[test]
    fn asks_for_the_newest_first_and_only_once() {
        let mut covers = Covers {
            scheduled: true,
            ..Default::default()
        };
        (0..60).for_each(|n| assert!(covers.get(key(n)).is_none()));
        covers.get(key(30));
        assert_eq!(covers.waiting.len(), MAX_WAITING);
        assert_eq!(covers.waiting.last(), Some(&key(30)));
        covers.failed.insert(key(99));
        covers.get(key(99));
        assert_ne!(covers.waiting.last(), Some(&key(99)));
    }
}
