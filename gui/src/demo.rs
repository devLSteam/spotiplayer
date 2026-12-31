//! Made-up music for trying the app without an account: `--demo`. Uses the
//! same library, player and pages as real music; only the sound is made of
//! tones and the covers are drawn.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use image::{Rgb, RgbImage};
use slint::{Rgb8Pixel, SharedPixelBuffer};
use spotiplayer_core::browse::{ArtistPage, Entry, Found, Kind, Library, Link, NewEpisode};
use spotiplayer_core::canvas::Canvas;
use spotiplayer_core::categories::{Category, Tile};
use spotiplayer_core::credits::{Credits, Person};
use spotiplayer_core::folders::Folders;
use spotiplayer_core::jam::{Jam, Member};
use spotiplayer_core::local;
use spotiplayer_core::notes::{Note, Notes};
use spotiplayer_core::people::{Activity, Profile};
use spotiplayer_core::settings::Settings;
use spotiplayer_core::sharing::Access;
use spotiplayer_core::social::{Chat, DaySong, DaySongs, Favourite, Message, Moment, Taste, What};
use spotiplayer_core::tempo::Tempo;
use spotiplayer_core::uri::LIKED_SONGS;
use spotiplayer_core::{Collection, Details, Error, Job, Line, Offer, Result};
#[cfg(not(target_os = "android"))]
use spotiplayer_player::{Context, Item};

use crate::account::now;
#[cfg(not(target_os = "android"))]
use crate::diary::{moment, Diary, Heard};
use crate::platform;
use crate::store::{self, SavedCollection, SavedTrack};
use crate::worker;

const ARTISTS: [&str; 8] = [
    "The Sample Band",
    "Ida Example",
    "Paper Harbour",
    "Lowland Choir",
    "Nova Placeholder",
    "Mock Orchestra",
    "Juno Testfield",
    "Static Gardens",
];
const FIRST: [&str; 12] = [
    "Paper", "Slow", "Glass", "Northern", "Quiet", "Electric", "Golden", "Second", "Hollow",
    "Velvet", "Distant", "Broken",
];
const SECOND: [&str; 12] = [
    "Lanterns",
    "Tide",
    "Harbour",
    "Lights",
    "Rooms",
    "Rain",
    "Hour",
    "Summer",
    "Mountains",
    "Static",
    "Signals",
    "Letters",
];

/// The parts of a made-up song, always the same for a number.
pub struct Song {
    pub title: String,
    pub artist: &'static str,
    pub album: String,
    pub cover: String,
    pub duration_ms: u32,
}

fn mix(number: u32) -> u32 {
    let mut x = number.wrapping_add(0x9e37_79b9);
    x = (x ^ (x >> 16)).wrapping_mul(0x045d_9f3b);
    x = (x ^ (x >> 16)).wrapping_mul(0x045d_9f3b);
    x ^ (x >> 16)
}

fn pick<T: Copy>(from: &[T], number: u32) -> T {
    from[number as usize % from.len()]
}

/// The episode of the audio drama and the part of it.
fn part_of(number: u32) -> Option<(u32, u32)> {
    let within = number.checked_sub(STORY)?;
    (within < 3 * STORY_PARTS).then_some((within / STORY_PARTS, within % STORY_PARTS))
}

/// The number of the album with this song.
fn album_with(number: u32) -> u32 {
    part_of(number).map_or(number / 9, |(episode, _)| STORY + episode)
}

/// Looks like a real id, but belongs to nothing.
pub fn id(number: u32) -> String {
    format!("0demo{number:017}")
}

pub fn song(number: u32) -> Song {
    if let Some((episode, part)) = part_of(number) {
        let name = pick(&FIRST, episode);
        return Song {
            title: format!("The {name} Clock (Part {:02})", part + 1),
            artist: ARTISTS[STORYTELLER],
            album: format!("Episode {}: The {name} Clock", episode + 11),
            cover: format!("demo:story{episode}"),
            duration_ms: 60_000 + mix(number) % 90_000,
        };
    }
    let album = mix(number / 9);
    let mut title = format!(
        "{} {}",
        pick(&FIRST, number),
        pick(&SECOND, number / 12 + number)
    );
    // Too long for most places.
    if number % 40 == 1 {
        title += " (From the Original Motion Picture Soundtrack) [Extended Night Version]";
    }
    Song {
        title: match number % 7 {
            3 => format!("{title} (feat. {})", pick(&ARTISTS, number / 7)),
            _ => title,
        },
        artist: pick(&ARTISTS, album),
        album: format!("{} {}", pick(&FIRST, album >> 4), pick(&SECOND, album >> 8)),
        cover: format!("demo:{}", album % 997),
        duration_ms: 120_000 + mix(number) % 150_000,
    }
}

/// Draws a cover: two colours and some shapes.
pub fn cover(seed: &str, size: u32) -> RgbImage {
    let random = mix(seed.bytes().fold(7, |sum, byte| mix(sum ^ u32::from(byte))));
    let channel = |shift: u32, low: u32| (low + (random >> shift) % 170) as f32;
    let from = [channel(0, 20), channel(5, 10), channel(10, 30)];
    let to = [channel(15, 60), channel(20, 50), channel(25, 40)];
    let (style, rings) = (random % 3, 2.0 + (random >> 7) as f32 % 5.0);
    RgbImage::from_fn(size, size, |x, y| {
        let (u, v) = (x as f32 / size as f32, y as f32 / size as f32);
        let shape = match style {
            0 => ((u - 0.5).hypot(v - 0.55) * rings * 2.0) as u32 % 2,
            1 => ((u + v) * rings) as u32 % 2,
            _ => u32::from(v > 0.62 + 0.1 * (u * rings * 2.0).sin()),
        };
        let part = (u * 0.3 + v * 0.7).clamp(0.0, 1.0);
        let light = if shape == 1 { 1.25 } else { 0.9 };
        let color = |i: usize| ((from[i] + (to[i] - from[i]) * part) * light).min(255.0) as u8;
        Rgb([color(0), color(1), color(2)])
    })
}

fn number_of(uri: &str) -> Option<u32> {
    uri.rsplit(':').next()?.strip_prefix("0demo")?.parse().ok()
}

/// The made-up things have ranges of numbers of their own.
const LISTS: u32 = 500_000;
const RADIOS: u32 = 700_000;
const NEW_LISTS: u32 = 900_000;
const ALBUMS: u32 = 10_000_000;
const PEOPLE: u32 = 20_000_000;
/// Parts of an audio drama, and as many albums.
const STORY: u32 = 5_000_000;
const STORY_PARTS: u32 = 40;
const STORYTELLER: usize = 0;
const SHOWS: u32 = 30_000_000;
const EPISODES: u32 = 40_000_000;
const PER_SHOW: u32 = 24;
/// From this one on, shows are audiobooks.
const BOOKS: u32 = 4;
const SHOW_NAMES: [(&str, &str); 7] = [
    ("Rooms and Echoes", "Studio Placeholder"),
    ("The Slow Hour", "Mara Muster"),
    ("Made-up Science", "Institute of Examples"),
    ("Two Chairs, One Tape", "Paper Harbour"),
    ("The Lighthouse That Was Not", "Erika Mustermann"),
    ("Counting Clouds", "John Doe"),
    ("A Short History of Examples", "Institute of Examples"),
];
const TOPICS: [&str; 6] = [
    "Why old houses hum",
    "A walk through the archive",
    "What the tide left behind",
    "Questions from listeners",
    "The trouble with silence",
    "Recording in the rain",
];

static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

struct Talk {
    title: String,
    show: u32,
    duration_ms: u32,
    number: u32,
}

fn talk(number: u32) -> Talk {
    let (show, nth) = ((number - EPISODES) / 100, (number - EPISODES) % 100);
    let topic = pick(&TOPICS, nth + show);
    Talk {
        title: match show {
            BOOKS.. => format!("Chapter {}: {topic}", nth + 1),
            _ => format!("{topic} ({})", PER_SHOW - nth),
        },
        show,
        duration_ms: 1_200_000 + mix(number) % 3_000_000,
        number: nth,
    }
}

/// The tone that stands for a track.
pub fn file(uri: &str) -> Option<String> {
    let number = number_of(uri).filter(|_| active())?;
    let length = match number {
        EPISODES.. => talk(number).duration_ms,
        _ => song(number).duration_ms,
    };
    Some(format!("demo:{number}:{length}"))
}

fn job(kind: &str, number: u32) -> Job {
    serde_json::from_value(serde_json::json!({
        "uri": format!("spotify:{kind}:{}", id(number)),
        "subdir": null, "numbered": false, "cover_url": null,
    }))
    .expect("made to fit")
}

/// Files of the user in one of the playlists. Only the first one is there.
const FILES: [(&str, &str, u32); 2] = [
    ("Tape from the Attic", "Ida Example", 30),
    ("Lost Demo", "Ida Example", 95),
];

fn file_jobs() -> impl Iterator<Item = Job> {
    FILES.iter().filter_map(|(title, artist, seconds)| {
        let (title, artist) = (title.replace(' ', "+"), artist.replace(' ', "+"));
        Job::of(&format!("spotify:local:{artist}::{title}:{seconds}")).ok()
    })
}

/// A quiet tone with tags, as a WAV file.
pub fn wav(title: &str, artist: &str, seconds: u32) -> Vec<u8> {
    const RATE: u32 = 8000;
    let chunk = |name: &str, data: &[u8]| {
        let length = (data.len() as u32).to_le_bytes();
        let pad = &[0][..data.len() % 2];
        [name.as_bytes(), &length, data, pad].concat()
    };
    // One channel with 16 bits.
    let format = [
        &[1, 0, 1, 0][..],
        &RATE.to_le_bytes(),
        &(RATE * 2).to_le_bytes(),
        &[2, 0, 16, 0],
    ];
    let info = [
        b"INFO".to_vec(),
        chunk("INAM", title.as_bytes()),
        chunk("IART", artist.as_bytes()),
    ];
    let sample = |n: u32| {
        let turn = n as f32 * 330.0 / RATE as f32 * std::f32::consts::TAU;
        ((turn.sin() * 3000.0) as i16).to_le_bytes()
    };
    let sound: Vec<u8> = (0..RATE * seconds).flat_map(sample).collect();
    let parts = [
        b"WAVE".to_vec(),
        chunk("fmt ", &format.concat()),
        chunk("LIST", &info.concat()),
        chunk("data", &sound),
    ];
    chunk("RIFF", &parts.concat())
}

fn detail(job: &Job) -> Option<Details> {
    if let Some(file) = local::details(&job.uri) {
        return Some(file);
    }
    let number = number_of(&job.uri.to_uri())?;
    let mut details = Details::sample();
    if number >= EPISODES {
        let talk = talk(number);
        details.known.title = talk.title;
        details.known.artist = pick(&SHOW_NAMES, talk.show).0.into();
        details.duration_ms = talk.duration_ms;
        details.cover_url = Some(format!("demo:show{}", talk.show));
        details.about = "Nobody said any of this. The hosts talk about rooms, sounds and what \
                         lies between them, and an example takes an unexpected turn."
            .into();
        details.date = now() - 86_400 * i64::from(talk.number * 5 + talk.show);
        return Some(details);
    }
    let song = song(number);
    let person = ARTISTS.iter().position(|name| *name == song.artist)?;
    details.known.title = song.title;
    let mut people = vec![person];
    // Some are by two.
    if number % 9 == 1 {
        people.push((person + 3) % ARTISTS.len());
    }
    let names: Vec<&str> = people.iter().map(|person| ARTISTS[*person]).collect();
    details.known.artist = names.join(", ");
    details.known.album.clone_from(&song.album);
    details.duration_ms = song.duration_ms;
    details.cover_url = Some(song.cover);
    details.offer = Offer::sample(song.duration_ms);
    details.album = Some(Link {
        uri: format!("spotify:album:{}", id(ALBUMS + album_with(number))),
        name: song.album,
    });
    let link = |person: usize| Link {
        uri: format!("spotify:artist:{}", id(PEOPLE + person as u32)),
        name: ARTISTS[person].into(),
    };
    details.artists = people.into_iter().map(link).collect();
    Some(details)
}

pub fn details(jobs: &[Job]) -> Vec<Option<Details>> {
    jobs.iter().map(detail).collect()
}

fn album(index: u32) -> Entry {
    let song = song(first_of(index));
    Entry {
        uri: format!("spotify:album:{}", id(ALBUMS + index)),
        kind: Kind::Album,
        title: song.album,
        subtitle: song.artist.into(),
        cover_url: Some(song.cover),
        added_at: 0,
    }
}

/// The first song of an album.
fn first_of(album: u32) -> u32 {
    match album.checked_sub(STORY) {
        Some(episode) => STORY + episode * STORY_PARTS,
        None => album * 9,
    }
}

fn person(index: u32) -> Entry {
    Entry {
        uri: format!("spotify:artist:{}", id(PEOPLE + index % 8)),
        kind: Kind::Artist,
        title: pick(&ARTISTS, index).into(),
        subtitle: String::new(),
        cover_url: Some(format!("demo:person{}", index % 8)),
        added_at: 0,
    }
}

fn show(index: u32) -> Entry {
    let (title, by) = pick(&SHOW_NAMES, index);
    Entry {
        uri: format!("spotify:show:{}", id(SHOWS + index)),
        kind: match index {
            BOOKS.. => Kind::Audiobook,
            _ => Kind::Podcast,
        },
        title: title.into(),
        subtitle: by.into(),
        cover_url: Some(format!("demo:show{index}")),
        added_at: 0,
    }
}

fn list(first: u32, count: u32, title: &str, by: &str) -> (Entry, u32) {
    let entry = Entry {
        uri: format!("spotify:playlist:{}", id(LISTS + first)),
        kind: Kind::Playlist,
        title: title.into(),
        subtitle: by.into(),
        cover_url: Some(format!("demo:{title}")),
        added_at: 0,
    };
    (entry, count)
}

fn lists() -> Vec<(Entry, u32)> {
    vec![
        list(100, 34, "Rainy Afternoons", "mara"),
        list(300, 58, "Running, but Slowly", "mara"),
        list(500, 120, "Focus", "mara"),
        list(800, 50, "𝓝𝓲𝓰𝓱𝓽 𝔇𝔯𝔦𝔳𝔢 ✧ 夜 🌙 ꧁ليل꧂", "mara"),
        list(1000, 30, "Weekly Findings", "Spotify"),
        list(1100, 50, "Quiet Mix", "Spotify"),
        list(1200, 50, "Paper Harbour Mix", "Spotify"),
        list(1300, 21, "Kitchen", "Ida"),
        list(100_000, 10_000, "Everything", "mara"),
    ]
}

/// What the made-up account has saved.
pub fn account(known: &Library) -> Library {
    if !known.entries.is_empty() {
        return known.clone();
    }
    let mut entries: Vec<Entry> = lists()
        .into_iter()
        .map(|(entry, _)| entry)
        .take(8)
        .collect();
    entries.extend((0..BOOKS + 1).map(show));
    entries.extend([3, 14, 25, 36, 47, 58].map(album));
    entries.extend([0, 2, 4, 5].map(person));
    for (index, entry) in entries.iter_mut().enumerate() {
        entry.added_at = now() - 86_400 * (i64::from(mix(index as u32 + 5)) % 200 + 1);
    }
    entries.insert(
        0,
        Entry {
            added_at: now(),
            ..album(STORY + 1)
        },
    );
    Library {
        user: "demo".into(),
        name: "mara".into(),
        entries,
        liked: (0..40)
            .map(|n| format!("spotify:track:{}", id(100 + n * 7)))
            .collect(),
        folders: {
            let lists: Vec<String> = lists().into_iter().map(|(list, _)| list.uri).collect();
            let (sport, quiet) = (
                "spotify:start-group:1:Sport",
                "spotify:start-group:2:Quiet+hours",
            );
            Folders::read([
                sport,
                &lists[1],
                "spotify:end-group:1",
                quiet,
                &lists[2],
                &lists[5],
                "spotify:end-group:2",
            ])
        },
    }
}

pub fn resolve(link: &str) -> Result<Collection> {
    let songs = |range: std::ops::Range<u32>| range.map(|n| job("track", n)).collect();
    let found = |kind, entry: Entry, jobs: Vec<Job>| Collection {
        kind,
        uri: entry.uri,
        title: entry.title,
        artist: entry.subtitle,
        cover_url: entry.cover_url,
        jobs,
        about: String::new(),
        editable: false,
    };
    if link == LIKED_SONGS {
        let entry = Entry {
            uri: link.into(),
            title: "Liked Songs".into(),
            ..Default::default()
        };
        let jobs = (0..40).map(|n| job("track", 100 + n * 7)).collect();
        return Ok(found("Playlist", entry, jobs));
    }
    let gone = || Error::Unavailable("This does not exist in the demo".into());
    let number = number_of(link).ok_or_else(gone)?;
    Ok(match Kind::of(link).ok_or_else(gone)? {
        Kind::Playlist => {
            let known = lists().into_iter().find(|(entry, _)| entry.uri == link);
            let (entry, count) = known.unwrap_or_else(|| {
                if number < NEW_LISTS {
                    return list(number - LISTS, 25, "Song Radio", "Spotify");
                }
                let (mut entry, _) = list(number - LISTS, 0, "New playlist", "mara");
                entry.cover_url = None;
                (entry, 0)
            });
            let first = number - LISTS;
            let mut jobs: Vec<Job> = songs(first..first + count);
            if entry.title == "Kitchen" {
                jobs.splice(0..0, file_jobs());
            }
            Collection {
                editable: entry.subtitle == "mara",
                ..found("Playlist", entry, jobs)
            }
        }
        Kind::Album => {
            let index = number.saturating_sub(ALBUMS);
            let first = first_of(index);
            let count = if index >= STORY { STORY_PARTS } else { 9 };
            found("Album", album(index), songs(first..first + count))
        }
        Kind::Podcast => {
            let index = number - SHOWS;
            let first = EPISODES + index * 100;
            Collection {
                about: "A podcast about things that do not exist, told slowly and with care. \
                        New episodes whenever the demo is started."
                    .into(),
                ..found(
                    show(index).kind.name(),
                    show(index),
                    (first..first + PER_SHOW)
                        .map(|n| job("episode", n))
                        .collect(),
                )
            }
        }
        Kind::Folder | Kind::Audiobook | Kind::Profile | Kind::Category => return Err(gone()),
        Kind::Artist => {
            let index = number - PEOPLE;
            found("Artist", person(index), songs(index * 50..index * 50 + 30))
        }
        Kind::Track => {
            let song = song(number);
            let entry = Entry {
                uri: link.into(),
                title: song.title,
                subtitle: song.artist.into(),
                cover_url: Some(song.cover),
                ..Default::default()
            };
            found("Track", entry, vec![job("track", number)])
        }
        Kind::Episode => {
            let entry = Entry {
                uri: link.into(),
                title: talk(number).title,
                ..show(talk(number).show)
            };
            found("Episode", entry, vec![job("episode", number)])
        }
    })
}

pub fn search(query: &str) -> Found {
    let query = query.trim().to_lowercase();
    let fits = |song: &Song| {
        song.title.to_lowercase().contains(&query) || song.artist.to_lowercase().contains(&query)
    };
    let numbers = (0..2000).filter(|n| fits(&song(*n))).step_by(3).take(30);
    let tracks: Vec<(Job, Details)> = numbers
        .filter_map(|n| {
            let job = job("track", n);
            let details = detail(&job)?;
            Some((job, details))
        })
        .collect();
    let people = 0..ARTISTS.len() as u32;
    Found {
        podcasts: Vec::new(),
        artists: people
            .map(person)
            .filter(|p| p.title.to_lowercase().contains(&query))
            .collect(),
        albums: (0..300)
            .map(album)
            .filter(|a| a.title.to_lowercase().contains(&query))
            .take(8)
            .collect(),
        tracks,
    }
}

fn index_of(artist: &str) -> u32 {
    number_of(artist).unwrap_or(PEOPLE).saturating_sub(PEOPLE) % 8
}

pub fn releases(artist: &str, singles: bool) -> Vec<Entry> {
    let index = index_of(artist);
    let name = person(index).title;
    let by = |n: &u32| song(n * 9).artist == name;
    let mut albums: Vec<Entry> = (0..400).filter(by).map(album).collect();
    if index as usize == STORYTELLER {
        albums.splice(0..0, (STORY..STORY + 3).rev().map(album));
    }
    if singles {
        albums.drain(..8.min(albums.len()));
    }
    albums
}

pub fn pictures(uris: &[String]) -> HashMap<String, String> {
    let picture = |uri: &String| Some((uri.clone(), person(index_of(uri)).cover_url?));
    uris.iter().filter_map(picture).collect()
}

pub fn artist(uri: &str) -> ArtistPage {
    let index = index_of(uri);
    let entry = person(index);
    let albums = releases(uri, false);
    let songs = (0..3600).filter(|n| song(*n).artist == entry.title);
    ArtistPage {
        about: format!(
            "{} never played a single note, as they were made up for this demo. Their records \
             are drawn by a small function, and all of their songs are quiet tones. Critics who were never born praised the first album, which does not exist either. The second one followed a year later and was even quieter.",
            entry.title
        ),
        popular: songs
            .step_by(17)
            .take(10)
            .map(|n| job("track", n))
            .collect(),
        singles: albums.iter().skip(8).take(6).cloned().collect(),
        albums: albums.into_iter().take(8).collect(),
        related: (1..6).map(|n| person(index + n)).collect(),
        uri: entry.uri,
        name: entry.title,
        cover_url: entry.cover_url,
    }
}

pub fn lyrics(uri: &str) -> Option<Vec<Line>> {
    let number = number_of(uri).filter(|n| *n < EPISODES && n % 5 != 4)?;
    let words = [
        "A window is open, the evening is slow",
        "I count every window, I don't miss the numbers",
        "",
        "And nobody sings in the room next to mine",
        "The tape keeps on turning, the needle is fine",
        "Hum with the engine and hum with the rain",
        "We say it once more and we say it again",
    ];
    let count = song(number).duration_ms / 5000;
    let line = |n: u32| Line {
        start_ms: Some(2000 + n * 5000),
        text: pick(&words, n + number).into(),
    };
    Some((0..count).map(line).collect())
}

pub fn new_playlist() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(NEW_LISTS);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("spotify:playlist:{}", id(number))
}

static JAM: Mutex<Option<Jam>> = Mutex::new(None);

pub fn jam() -> Option<Jam> {
    JAM.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

pub fn start_jam(own: bool) -> Jam {
    let member = |index: u32| {
        let friend = friend(index);
        Member {
            id: friend.uri,
            name: friend.title,
            cover_url: friend.cover_url,
            ..Default::default()
        }
    };
    let me = Member {
        id: "me".into(),
        name: "Mara".into(),
        cover_url: Some("demo:mara".into()),
        this: true,
        ..Default::default()
    };
    let mut members = vec![me, member(0), member(1)];
    if !own {
        members.swap(0, 1);
    }
    members[0].host = true;
    let jam = Jam {
        id: "demo".into(),
        token: "4Zp0fTnFbdXHjbXKgmUwCw".into(),
        own,
        members,
        here: true,
        device_name: if own {
            platform::THIS_DEVICE
        } else {
            "Kitchen speaker"
        }
        .into(),
        ..Default::default()
    };
    *JAM.lock().unwrap_or_else(PoisonError::into_inner) = Some(jam.clone());
    jam
}

pub fn leave_jam() {
    *JAM.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Every tenth song is unknown, so the app has to listen itself.
pub fn tempos(uris: &[String]) -> HashMap<String, Tempo> {
    let tempo = |uri: &String| {
        let number = number_of(uri).filter(|number| number % 10 != 9)?;
        let hour = 1 + mix(number) % 12;
        let tempo = Tempo {
            bpm: 72.0 + (mix(number) >> 4) as f32 % 100.0,
            key: String::new(),
            camelot: format!("{hour}{}", pick(&["A", "B"], number)),
        };
        Some((uri.clone(), tempo))
    };
    uris.iter().filter_map(tempo).collect()
}

const MOODS: [&str; 12] = [
    "Music",
    "Podcasts",
    "Audiobooks",
    "Made for nobody",
    "New releases",
    "Rainy days",
    "Pop",
    "Sleep",
    "Focus",
    "Rock",
    "Workout",
    "Jazz",
];

fn tile(number: u32) -> Tile {
    let light = |shift: u32| 40 + ((mix(number) >> shift) % 150) as u8;
    Tile {
        uri: format!("spotify:page:{}", id(number)),
        title: pick(&MOODS, number).into(),
        color: [light(0), light(8), light(16)],
        cover_url: Some(format!("demo:mood{number}")),
    }
}

pub fn categories() -> Vec<Tile> {
    (0..MOODS.len() as u32).map(tile).collect()
}

pub fn category(uri: &str) -> Category {
    let number = number_of(uri).unwrap_or(0);
    let tile = tile(number);
    let lists = lists().into_iter().map(|(list, _)| list).take(6);
    let books = (0..3).map(|n| show(BOOKS + n));
    let mut shelves = vec![
        (format!("Popular in {}", tile.title), lists.collect()),
        (
            "New albums".into(),
            (number..number + 8).map(album).collect(),
        ),
        ("Artists".into(), (number..number + 6).map(person).collect()),
    ];
    if tile.title == "Audiobooks" {
        shelves = vec![("Listen to a book".into(), books.collect())];
    }
    Category {
        tiles: match number {
            0 => (6..12).map(self::tile).collect(),
            _ => Vec::new(),
        },
        title: tile.title,
        color: Some(tile.color),
        shelves,
    }
}

/// Every other song has one.
pub fn canvas(track: &str) -> Option<Canvas> {
    let number = number_of(track).unwrap_or(0);
    number.is_multiple_of(2).then(|| Canvas {
        url: "demo:waves".into(),
        moving: true,
    })
}

/// Drawn instead of a video.
#[derive(Default)]
pub struct Waves(u32);

impl crate::canvas::Pictures for Waves {
    fn next(&mut self) -> Option<(SharedPixelBuffer<Rgb8Pixel>, Duration)> {
        const WIDTH: u32 = 90;
        const HEIGHT: u32 = 160;
        const FRAMES: u32 = 60;
        let turn = self.0 as f32 / FRAMES as f32 * std::f32::consts::TAU;
        let time = Duration::from_millis(u64::from(self.0) * 66);
        self.0 = (self.0 + 1) % FRAMES;
        let mut pixels = SharedPixelBuffer::new(WIDTH, HEIGHT);
        for (index, pixel) in pixels.make_mut_slice().iter_mut().enumerate() {
            let (x, y) = (index as u32 % WIDTH, index as u32 / WIDTH);
            let (x, y) = (x as f32 / WIDTH as f32, y as f32 / HEIGHT as f32);
            let wave = (x * 5.0 + turn).sin() * 0.06 + (x * 3.0 - turn).sin() * 0.05;
            let light = |shift: f32| {
                let depth = ((y + wave - shift) * 4.0).floor() / 4.0;
                (40.0 + 180.0 * (1.0 - depth).clamp(0.0, 1.0)) as u8
            };
            *pixel = Rgb8Pixel::new(light(0.3) / 2, light(0.0) / 2, light(0.1));
        }
        Some((pixels, time))
    }
}

pub fn credits(track: &str) -> Credits {
    let number = number_of(track).unwrap_or(0);
    let person = |index: u32, roles: &str| {
        let entry = person(index);
        Person {
            uri: entry.uri,
            name: entry.title,
            roles: roles.into(),
            cover_url: entry.cover_url,
        }
    };
    let unknown = Person {
        name: "Max Muster".into(),
        roles: "Mixing Engineer".into(),
        ..Default::default()
    };
    Credits {
        groups: vec![
            (
                "Artists".into(),
                vec![person(number, "Main Artist, Vocals")],
            ),
            (
                "Composition".into(),
                vec![person(number + 1, "Composer, Lyricist")],
            ),
            (
                "Production".into(),
                vec![person(number + 2, "Producer"), unknown],
            ),
        ],
        sources: vec!["Studio Placeholder".into()],
    }
}

const FRIENDS: [&str; 5] = ["Ida", "Jonas", "Lea", "Max", "Nora"];

fn friend(index: u32) -> Entry {
    let name = pick(&FRIENDS, index);
    Entry {
        uri: format!("spotify:user:{}", name.to_lowercase()),
        kind: Kind::Profile,
        title: name.into(),
        cover_url: Some(format!("demo:friend{name}")),
        ..Default::default()
    }
}

pub fn profile(uri: &str) -> Profile {
    let person = (0..FRIENDS.len() as u32).map(friend).find(|f| f.uri == uri);
    let own = person.is_none();
    let person = person.unwrap_or_else(|| Entry {
        title: "mara".into(),
        cover_url: Some("demo:mara".into()),
        ..Default::default()
    });
    let lists = lists().into_iter().map(|(list, _)| list);
    let by = if own { "mara" } else { "Ida" };
    Profile {
        uri: uri.into(),
        name: person.title,
        cover_url: person.cover_url,
        followers: 12,
        following: 5,
        followed: !own,
        artists: (2..7).map(self::person).collect(),
        playlists: lists.filter(|list| list.subtitle == by).collect(),
    }
}

pub fn followers(uri: &str, following: bool) -> Vec<Entry> {
    let mut people: Vec<Entry> = (0..FRIENDS.len() as u32).map(friend).collect();
    people.retain(|person| person.uri != uri);
    if following {
        people.extend((0..3).map(person));
    }
    people
}

pub fn friends() -> Vec<Activity> {
    let activity = |index: u32| {
        let (person, number) = (friend(index), 40 + index * 31);
        let (song, album) = (song(number), album(number / 9));
        Activity {
            uri: person.uri,
            name: person.title,
            cover_url: person.cover_url,
            track: format!("spotify:track:{}", id(number)),
            title: song.title,
            artist: song.artist.into(),
            track_cover: Some(song.cover),
            context: album.uri,
            context_name: album.title,
            time: now() - i64::from(index * index * index) * 3000,
            playing: index == 0,
        }
    };
    (0..FRIENDS.len() as u32).map(activity).collect()
}

pub fn notes() -> Notes {
    let note = |index: u32, text: &str, song: Option<u32>, tags: &[&str]| Note {
        id: format!("note{index}"),
        by: FRIENDS[index as usize].to_lowercase(),
        text: text.into(),
        track: song.map(|number| format!("spotify:track:{}", id(number))),
        start_ms: 42_000,
        tags: tags.iter().map(|tag| tag.to_string()).collect(),
        made_at: now() - i64::from(index + 1) * 5000,
        until: now() + 60_000,
        ..Default::default()
    };
    Notes {
        me: Some("demo".into()),
        notes: vec![
            note(
                1,
                "This one for the drive tonight",
                Some(71),
                &["demo", "lea"],
            ),
            note(2, "", Some(102), &[]),
            note(4, "Who has a spare ticket?", None, &[]),
        ],
        answers: Vec::new(),
    }
}

fn address(number: u32) -> Option<String> {
    Some(format!("spotify:track:{}", id(number)))
}

/// What was written with this friend.
pub fn messages(name: &str) -> Vec<Message> {
    let texts: &[(bool, What, &str, Option<u32>, u32)] = &match name {
        "jonas" => vec![
            (false, What::Text, "Are you coming on Saturday?", None, 0),
            (true, What::Text, "Sure, I bring the speakers", None, 0),
            (false, What::Song, "For the way there", Some(71), 0),
            (true, What::Moment, "This drop!", Some(71), 83_000),
            (false, What::Reaction, "🔥", Some(102), 0),
            (
                false,
                What::Jam,
                "https://open.spotify.com/socialsession/demo",
                None,
                0,
            ),
        ],
        "lea" => vec![(true, What::Song, "", Some(102), 0)],
        "max" => vec![(false, What::Text, "Hi, we met at the concert", None, 0)],
        _ => Vec::new(),
    };
    let last = texts.len() as i64;
    let message =
        |(i, (mine, kind, text, song, at_ms)): (usize, &(bool, What, &str, Option<u32>, u32))| {
            Message {
                id: i as i64 + 1,
                mine: *mine,
                kind: *kind,
                text: text.to_string(),
                track: song.and_then(address),
                at_ms: *at_ms,
                made_at: now() - (last - i as i64) * 700,
            }
        };
    texts.iter().enumerate().map(message).collect()
}

pub fn social() -> (Vec<Chat>, Vec<Moment>, DaySongs, Vec<Taste>) {
    let chat = |with: &str, accepted: bool, unread: usize| Chat {
        id: with.into(),
        with: with.into(),
        accepted,
        asked: false,
        read: 4,
        unread,
        last: messages(with).pop().unwrap_or_default(),
    };
    let day_song = |by: &str, number: u32| DaySong {
        by: by.into(),
        track: address(number).unwrap_or_default(),
    };
    let taste = |by: &str, minutes: u32, first: u32| Taste {
        by: by.into(),
        week: monday(),
        minutes,
        artists: (first..first + 12)
            .map(|index| {
                let artist = person(index);
                Favourite {
                    uri: artist.uri,
                    name: artist.title,
                }
            })
            .collect(),
    };
    (
        vec![
            chat("jonas", true, 2),
            chat("max", false, 1),
            chat("lea", true, 0),
        ],
        Vec::new(),
        DaySongs {
            own: None,
            count: 2,
            songs: vec![day_song("lea", 55), day_song("ida", 140)],
        },
        vec![
            taste("ida", 742, 0),
            taste("jonas", 311, 2),
            taste("nora", 95, 5),
        ],
    )
}

fn monday() -> String {
    use chrono::Datelike;
    let day = chrono::Local::now().date_naive();
    let past = day.weekday().num_days_from_monday();
    (day - chrono::Days::new(past.into())).to_string()
}

pub fn invitation(kind: &str) -> String {
    format!("https://open.spotify.com/{kind}/demo")
}

static ACCESS: Mutex<Access> = Mutex::new(Access::Listen);

pub fn access() -> Access {
    *ACCESS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn set_access(access: Access) {
    *ACCESS.lock().unwrap_or_else(PoisonError::into_inner) = access;
}

pub fn pins() -> Vec<String> {
    vec![lists()[0].0.uri.clone(), show(BOOKS).uri]
}

pub fn radio(uri: &str) -> String {
    let first = number_of(uri).unwrap_or(0) % 50 * 100;
    format!("spotify:playlist:{}", id(RADIOS + first))
}

pub fn new_episodes(shows: &[String]) -> Vec<NewEpisode> {
    let episodes = shows.iter().filter_map(|uri| {
        let show = number_of(uri)? - SHOWS;
        let job = job("episode", EPISODES + show * 100);
        Some(NewEpisode {
            show: uri.clone(),
            details: detail(&job)?,
            job,
        })
    });
    episodes.collect()
}

fn track(number: u32, done: bool) -> SavedTrack {
    let song = song(number);
    SavedTrack {
        job: job("track", number),
        title: song.title,
        artist: song.artist.into(),
        album: song.album,
        duration: worker::duration(song.duration_ms),
        cover_url: Some(song.cover),
        offer: None,
        known: None,
        done,
        detail: if done {
            "OGG · 8.1 MB".into()
        } else {
            String::new()
        },
        file: if done {
            format!("demo:{number}:{}", song.duration_ms)
        } else {
            String::new()
        },
        links: None,
    }
}

/// A list of `count` songs from `first` on, of which some are downloaded.
fn collection(
    (kind, title, artist): (&str, &str, &str),
    first: u32,
    count: u32,
    done: u32,
) -> SavedCollection {
    let seed = format!("demo:{title}");
    let picture = cover(title, 64);
    let tint = crate::artwork::tint(&picture);
    let address = kind.to_lowercase();
    SavedCollection {
        follow: false,
        editable: false,
        uri: format!("spotify:{address}:{}", id(first + 500_000)),
        kind: kind.into(),
        title: title.into(),
        artist: artist.into(),
        info: format!("{count} songs"),
        cover_url: Some(seed),
        tint: [tint.red(), tint.green(), tint.blue()],
        added_at: 0,
        about: String::new(),
        tracks: (0..count).map(|i| track(first + i, i < done)).collect(),
    }
}

fn saved(large: bool) -> Vec<SavedCollection> {
    let mut all = vec![
        collection(("Playlist", "Rainy Afternoons", "mara"), 100, 34, 0),
        collection(("Album", "Second Summer", "Ida Example"), 200, 11, 11),
        collection(("Playlist", "Running, but Slowly", "mara"), 300, 58, 12),
        collection(("Album", "Hollow Signals", "Static Gardens"), 400, 9, 0),
        collection(("Playlist", "Focus", "mara"), 500, 120, 0),
        collection(("Album", "Paper Lanterns", "The Sample Band"), 700, 12, 12),
        collection(
            ("Playlist", "𝓝𝓲𝓰𝓱𝓽 𝔇𝔯𝔦𝔳𝔢 ✧ 夜 🌙 ꧁ليل꧂", "mara"),
            800,
            50,
            7,
        ),
    ];
    if large {
        all.push(collection(
            ("Playlist", "Everything", "mara"),
            100_000,
            10_000,
            20,
        ));
    }
    all
}

/// Half a year of somebody who likes music, mostly in the evening.
#[cfg(not(target_os = "android"))]
fn diary() -> Diary {
    let mut diary = Diary::default();
    let (today, _) = moment(now());
    let lists = lists();
    for ago in (0..190).rev() {
        let day = today - ago;
        let luck = mix(ago as u32 + 77);
        // Some days are without music.
        let songs = match luck % 9 {
            0 if ago > 12 => 0,
            busy => 4 + busy * 3 + luck / 9 % 8,
        };
        for n in 0..songs {
            let luck = mix(ago as u32 * 1000 + n);
            // Favorites come again and again.
            let number = match luck % 3 {
                0 => 100 + luck / 3 % 6,
                1 => 200 + luck / 3 % 40,
                _ => 300 + luck / 3 % 600 + (190 - ago as u32) * 2,
            };
            let song = song(number);
            let item = Item {
                uri: format!("spotify:track:{}", id(number)),
                title: song.title,
                artist: song.artist.into(),
                album: song.album,
                cover_url: Some(song.cover),
                ..Default::default()
            };
            let skipped = (luck / 7).is_multiple_of(8);
            let heard = Heard {
                plays: u32::from(!skipped),
                ms: if skipped {
                    9_000
                } else {
                    150_000 + u64::from(luck % 90) * 1000
                },
                skips: skipped.into(),
            };
            let hour = [7, 8, 8, 12, 16, 17, 18, 19, 20, 20, 21, 21, 21, 22, 22, 23];
            let hour = pick(&hour, luck / 11);
            let (list, _) = &lists[(luck / 13) as usize % lists.len()];
            let context = Context {
                uri: list.uri.clone(),
                kind: "Playlist".into(),
                title: list.title.clone(),
            };
            let person = ARTISTS.iter().position(|name| *name == song.artist);
            let artist = Link {
                uri: format!("spotify:artist:{}", id(PEOPLE + person.unwrap_or(0) as u32)),
                name: song.artist.into(),
            };
            diary.add(day, &item, &[artist], heard);
            diary.add_time(day, hour, heard.ms, Some(&context));
        }
    }
    diary
}

/// Creates a fresh library in a folder of its own, away from the real one.
#[cfg(not(target_os = "android"))]
pub fn prepare() -> Result<()> {
    let folder = std::env::temp_dir().join("spotiplayer-demo");
    // Only the leftovers of the last demo are in there.
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder)?;
    let files = folder.join("Files");
    std::fs::create_dir_all(&files)?;
    let (title, artist, seconds) = FILES[0];
    std::fs::write(files.join("tape.wav"), wav(title, artist, seconds))?;
    platform::use_folder(folder);
    let settings = Settings {
        local_dir: Some(files),
        ..Default::default()
    };
    settings.save(&platform::settings_path())?;
    ACTIVE.store(true, Ordering::Relaxed);
    let large = std::env::args().any(|arg| arg == "--large");
    let path = platform::settings_path().with_file_name("library.json");
    store::save(&path, &saved(large))?;
    crate::account::save("listening.json", &diary());
    // One list is mixed.
    let track = |number| format!("spotify:track:{}", id(number));
    let mix = serde_json::json!({
        "lists": [format!("spotify:playlist:{}", id(LISTS + 100))],
        "chosen": { track(101): { track(102): { "kind": "echo", "bars": 2 } } },
    });
    crate::account::save("mix.json", &mix);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_up_a_library() {
        let library = saved(true);
        assert_eq!(library.last().unwrap().tracks.len(), 10_000);
        let mut addresses: Vec<&str> = library.iter().map(|c| c.uri.as_str()).collect();
        addresses.sort();
        addresses.dedup();
        assert_eq!(addresses.len(), library.len());
    }

    #[test]
    fn covers_differ() {
        assert_ne!(cover("1", 16), cover("2", 16));
    }
}
