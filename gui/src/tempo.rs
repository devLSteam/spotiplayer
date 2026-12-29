//! How fast songs are: shown in the player and used to sort lists. Spotify
//! is asked first. Only for songs it says nothing about, the player listens
//! itself. What is known stays known. UI thread only.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, SharedString, Timer};
use spotiplayer_core::browse::Kind;
use spotiplayer_core::tempo::Tempo;
use spotiplayer_core::Client;
use spotiplayer_player::{tempo_distance, Key};

use crate::account::{load, save};
use crate::{library, mix, playback, App, Controller, Playback, Track};

const FILE: &str = "tempo.json";
const ORDERS: &str = "orders.json";
/// Between two questions about a long list.
const PAUSE: Duration = Duration::from_millis(400);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Known {
    #[serde(flatten)]
    tempo: Tempo,
    /// Found out here.
    #[serde(default)]
    guessed: bool,
}

impl Known {
    fn text(&self) -> String {
        let about = if self.guessed { "≈ " } else { "" };
        format!("{about}{:.0} BPM", self.tempo.bpm)
    }

    /// With the key, for the player.
    fn long_text(&self) -> String {
        let keys = [&self.tempo.key, &self.tempo.camelot];
        let keys = keys.into_iter().filter(|key| !key.is_empty());
        let keys: Vec<&str> = keys.map(String::as_str).collect();
        match keys.is_empty() {
            true => self.text(),
            false => format!("{} • {}", self.text(), keys.join(" / ")),
        }
    }
}

/// How a list is sorted, without changing it at Spotify.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Order {
    #[default]
    Own,
    Title,
    Artist,
    Slow,
    Fast,
    /// Songs that go together follow each other.
    Mix,
}

impl Order {
    pub const ALL: [(Self, &str); 6] = [
        (Self::Own, "Own order"),
        (Self::Title, "Title"),
        (Self::Artist, "Artist"),
        (Self::Slow, "Tempo, slow songs first"),
        (Self::Fast, "Tempo, fast songs first"),
        (Self::Mix, "For mixing"),
    ];

    fn by_tempo(self) -> bool {
        matches!(self, Self::Slow | Self::Fast | Self::Mix)
    }

    /// Ready to sort these.
    pub fn of(self, tracks: impl Iterator<Item = Track>) -> Sorting {
        let places = match self {
            Self::Mix => places(tracks.map(|track| {
                let known = known(&track.uri).unwrap_or_default();
                (track.uri, known.bpm, Key::read(&known.camelot))
            })),
            _ => HashMap::new(),
        };
        Sorting {
            order: self,
            places,
        }
    }

    fn compare(self, a: &Track, b: &Track) -> Ordering {
        let text = |a: &SharedString, b: &SharedString| a.to_lowercase().cmp(&b.to_lowercase());
        let first = match self {
            Self::Own | Self::Mix => Ordering::Equal,
            Self::Title => text(&a.title, &b.title),
            Self::Artist => text(&a.artist, &b.artist),
            // Unknown ones are at the end in any case.
            Self::Slow | Self::Fast => match (a.bpm > 0.0, b.bpm > 0.0) {
                (true, true) if self == Self::Slow => a.bpm.total_cmp(&b.bpm),
                (true, true) => b.bpm.total_cmp(&a.bpm),
                (a, b) => b.cmp(&a),
            },
        };
        first.then(a.number.cmp(&b.number))
    }
}

pub struct Sorting {
    order: Order,
    /// Of the songs by their address, if each depends on the one before.
    places: HashMap<SharedString, usize>,
}

impl Sorting {
    pub fn compare(&self, a: &Track, b: &Track) -> Ordering {
        let place = |track: &Track| self.places.get(&track.uri).copied().unwrap_or(usize::MAX);
        let first = match self.order {
            Order::Mix => place(a).cmp(&place(b)),
            _ => Ordering::Equal,
        };
        first.then_with(|| self.order.compare(a, b))
    }
}

/// How far to look for the next song among those of similar tempo, so that
/// long lists take no time.
const NEAR: usize = 50;

/// Goes from the first song always to the one that fits best.
fn places(
    songs: impl Iterator<Item = (SharedString, f32, Option<Key>)>,
) -> HashMap<SharedString, usize> {
    let mut seen = HashSet::new();
    let songs = songs.filter(|(uri, ..)| seen.insert(uri.clone()));
    let (mut left, unknown): (Vec<_>, Vec<_>) = songs.partition(|(_, bpm, _)| *bpm > 0.0);
    let mut places = HashMap::new();
    if !left.is_empty() {
        let mut current = left.remove(0);
        left.sort_by(|a, b| a.1.total_cmp(&b.1));
        while !left.is_empty() {
            // Half and double the tempo fit, too.
            let near = [0.5, 1.0, 2.0].into_iter().flat_map(|times| {
                let middle = left.partition_point(|song| song.1 < current.1 * times);
                middle.saturating_sub(NEAR)..(middle + NEAR).min(left.len())
            });
            let far = |song: &(SharedString, f32, Option<Key>)| {
                let key = current.2.zip(song.2).map_or(2, |(a, b)| a.distance(b)) as f32;
                // A key next to it is as good as the same.
                tempo_distance(current.1, song.1) * 100.0 + (key - 1.0).max(0.0) * 4.0 + key * 0.5
            };
            let best = near.min_by(|a, b| far(&left[*a]).total_cmp(&far(&left[*b])));
            let next = left.remove(best.unwrap_or(0));
            let last = std::mem::replace(&mut current, next);
            places.insert(last.0, places.len());
        }
        places.insert(current.0, places.len());
    }
    for (uri, ..) in unknown {
        places.insert(uri, places.len());
    }
    places
}

#[derive(Default)]
struct State {
    known: HashMap<String, Known>,
    /// Spotify said nothing about these since the start.
    unknown: HashSet<String>,
    orders: HashMap<String, Order>,
    /// The player listens to this one.
    listening: String,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State {
        known: load(FILE),
        orders: load(ORDERS),
        ..Default::default()
    });
}

fn keep() {
    static WRITING: Mutex<()> = Mutex::new(());
    let known = STATE.with_borrow(|state| state.known.clone());
    std::thread::spawn(move || {
        let _one = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        save(FILE, &known);
    });
}

fn is_missing(uri: &str) -> bool {
    Kind::of(uri) == Some(Kind::Track)
        && STATE.with_borrow(|state| {
            let known = state.known.get(uri);
            // Spotify may know better by now what was a guess.
            known.is_none_or(|known| known.guessed) && !state.unknown.contains(uri)
        })
}

/// Asks Spotify about these, one part after the other. Then or after a
/// failure comes `done`.
fn ask(
    c: &Rc<Controller>,
    mut uris: Vec<String>,
    done: impl FnOnce(&App, Option<String>) + Send + 'static,
) {
    let rest = uris.split_off(uris.len().min(Client::DETAILS));
    let asked = uris.clone();
    c.worker.ask(
        move |source| async move { source.tempos(&uris).await },
        move |app, answer| {
            let mut answer = match answer {
                Ok(answer) => answer,
                Err(e) => return done(app, Some(e)),
            };
            STATE.with_borrow_mut(|state| {
                for uri in asked {
                    match answer.remove(&uri) {
                        Some(tempo) => {
                            let guessed = false;
                            state.known.insert(uri, Known { tempo, guessed });
                        }
                        None => drop(state.unknown.insert(uri)),
                    }
                }
            });
            if rest.is_empty() {
                keep();
                return done(app, None);
            }
            Timer::single_shot(PAUSE, move || {
                playback::with_controller(|c| ask(c, rest, done));
            });
        },
    );
}

pub fn known(uri: &str) -> Option<Tempo> {
    STATE.with_borrow(|state| state.known.get(uri).map(|known| known.tempo.clone()))
}

/// As rows of a list that is mixed show it.
pub fn short_text(uri: &str) -> String {
    let text = STATE.with_borrow(|state| state.known.get(uri).map(Known::text));
    text.unwrap_or_default().to_lowercase()
}

/// Asks about those of these songs that nothing is known about, once.
pub fn find(c: &Rc<Controller>, mut uris: Vec<String>, done: fn(&App)) {
    uris.retain(|uri| known(uri).is_none() && is_missing(uri));
    if !uris.is_empty() {
        ask(c, uris, move |app, _| done(app));
    }
}

/// Shows what is known about the song in the player, if it is part of a mix.
pub fn show(app: &App, uri: &str) {
    let text = STATE.with_borrow(|state| state.known.get(uri).map(Known::long_text));
    let playback = app.global::<Playback>();
    // Nobody dances to a story.
    let song = !playback.get_podcast();
    let mixed = playback::context_uri().is_some_and(|list| mix::is_on(&list));
    let text = text.into_iter().chain(["Mix".to_string()]);
    let text: Vec<String> = text.filter(|_| song && mixed).collect();
    playback.set_tempo(text.join(" • ").into());
}

/// Finds out about the song in the open player, and those that follow while
/// at it.
pub fn look_up(c: &Rc<Controller>, app: &App, current: &str, next: Vec<String>) {
    show(app, current);
    if Kind::of(current) != Some(Kind::Track) || app.global::<Playback>().get_podcast() {
        return;
    }
    let current = current.to_string();
    if !is_missing(&current) {
        return listen(&current);
    }
    let mut uris = vec![current.clone()];
    for uri in next {
        if uris.len() < Client::DETAILS && is_missing(&uri) && !uris.contains(&uri) {
            uris.push(uri);
        }
    }
    ask(c, uris, move |app, _| {
        if app.global::<Playback>().get_uri() == current {
            show(app, &current);
            listen(&current);
        }
    });
}

/// The last resort.
fn listen(uri: &str) {
    let wanted = STATE.with_borrow_mut(|state| {
        let wanted = !state.known.contains_key(uri) && state.listening != uri;
        if wanted {
            state.listening = uri.into();
        }
        wanted
    });
    if wanted {
        playback::find_tempo(uri);
    }
}

/// 0 if nobody knows.
pub fn bpm_of(uri: &str) -> f32 {
    STATE.with_borrow(|state| state.known.get(uri).map_or(0.0, |known| known.tempo.bpm))
}

/// The player has found the tempo itself.
pub fn heard(app: &App, uri: String, bpm: f32) {
    let playing = app.global::<Playback>().get_uri() == uri;
    STATE.with_borrow_mut(|state| {
        state.known.entry(uri.clone()).or_insert_with(|| Known {
            tempo: Tempo {
                bpm,
                ..Default::default()
            },
            guessed: true,
        });
    });
    keep();
    mix::learned(app);
    if playing {
        show(app, &uri);
    }
}

/// What goes into a backup.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    known: HashMap<String, Known>,
    orders: HashMap<String, Order>,
}

pub fn kept() -> Kept {
    STATE.with_borrow(|state| Kept {
        known: state.known.clone(),
        orders: state.orders.clone(),
    })
}

/// Takes over what the account says.
pub fn replace(kept: Kept) {
    STATE.with_borrow_mut(|state| {
        (state.known, state.orders) = (kept.known, kept.orders);
        save(ORDERS, &state.orders);
    });
    keep();
}

/// Adds what is not known here.
pub fn merge(kept: Kept) {
    STATE.with_borrow_mut(|state| {
        for (uri, known) in kept.known {
            state.known.entry(uri).or_insert(known);
        }
        for (list, order) in kept.orders {
            state.orders.entry(list).or_insert(order);
        }
        save(ORDERS, &state.orders);
    });
    keep();
}

pub fn order_of(list: &str) -> Order {
    STATE.with_borrow(|state| state.orders.get(list).copied().unwrap_or_default())
}

/// Writes the tempo into the rows, or takes it out again.
pub fn fill(order: Order, track: &mut Track) {
    let known = STATE.with_borrow(|state| state.known.get(track.uri.as_str()).cloned());
    let known = known.filter(|_| order.by_tempo());
    track.bpm = known.as_ref().map_or(0.0, |known| known.tempo.bpm);
}

pub fn sort(c: &Rc<Controller>, app: &App, id: i32, order: Order) {
    let Some(list) = library::find(id) else {
        return;
    };
    STATE.with_borrow_mut(|state| {
        match order {
            Order::Own => state.orders.remove(list.uri.as_str()),
            order => state.orders.insert(list.uri.to_string(), order),
        };
        save(ORDERS, &state.orders);
    });
    library::sorted(app, id);
    mix::refresh(app);
    if order.by_tempo() {
        let mut uris = library::uris(id);
        uris.retain(|uri| is_missing(uri));
        if uris.is_empty() {
            return;
        }
        app.set_notice("Looking up the tempo of the songs…".into());
        ask(c, uris, move |app, error| {
            app.set_notice(Default::default());
            library::sorted(app, id);
            mix::learned(app);
            if let Some(e) = error {
                app.set_message(e.into());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_unknown_ones_last() {
        let track = |number, title: &str, bpm| Track {
            number,
            title: title.into(),
            bpm,
            ..Default::default()
        };
        let mut tracks = [
            track(1, "b", 0.0),
            track(2, "C", 90.0),
            track(3, "a", 140.0),
            track(4, "d", 90.0),
        ];
        let mut sorted = |order: Order| {
            let sorting = order.of(tracks.iter().cloned());
            tracks.sort_by(|a, b| sorting.compare(a, b));
            tracks.clone().map(|track| track.number)
        };
        assert_eq!(sorted(Order::Slow), [2, 4, 3, 1]);
        assert_eq!(sorted(Order::Fast), [3, 2, 4, 1]);
        assert_eq!(sorted(Order::Title), [3, 1, 2, 4]);
        assert_eq!(sorted(Order::Own), [1, 2, 3, 4]);
    }

    #[test]
    fn puts_together_what_can_be_mixed() {
        let song = |uri: &str, bpm, key: &str| (SharedString::from(uri), bpm, Key::read(key));
        let songs = [
            song("first", 120.0, "8A"),
            song("far", 95.0, "3B"),
            song("unknown", 0.0, ""),
            song("double", 61.0, "8A"),
            song("clash", 121.0, "2A"),
            song("next", 122.0, "9A"),
            // Twice in the list.
            song("first", 120.0, "8A"),
        ];
        let places = places(songs.into_iter());
        let mut order: Vec<_> = places.iter().collect();
        order.sort_by_key(|(_, place)| **place);
        let order: Vec<&str> = order.into_iter().map(|(uri, _)| uri.as_str()).collect();
        assert_eq!(order[0], "first");
        assert_eq!(order[4..], ["far", "unknown"]);
        assert_eq!(order[3], "clash");
        // Long lists are sorted at once.
        let many = (0..10_000).map(|n| {
            let key = Key::read(&format!("{}A", n % 12 + 1));
            (
                SharedString::from(n.to_string()),
                60.0 + (n * 7 % 1200) as f32 / 10.0,
                key,
            )
        });
        let begin = std::time::Instant::now();
        assert_eq!(super::places(many).len(), 10_000);
        assert!(begin.elapsed().as_secs() < 5);
    }

    #[test]
    fn says_what_is_a_guess() {
        let mut known = Known::default();
        known.tempo.bpm = 127.6;
        known.tempo.camelot = "5B".into();
        assert_eq!(known.long_text(), "128 BPM • 5B");
        known.guessed = true;
        assert_eq!(known.text(), "≈ 128 BPM");
        let text = serde_json::to_string(&known).unwrap();
        assert_eq!(serde_json::from_str::<Known>(&text).unwrap(), known);
    }
}
