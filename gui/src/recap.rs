//! Shows what was listened to: as diagrams, and as cards one after the other.
//! It stays on this device, unless the user has an account.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use spotiplayer_core::browse::{Entry, Kind, Link};
use spotiplayer_core::uri::LIKED_SONGS;
use spotiplayer_core::{Client, Job};
use spotiplayer_player::{Context, Item};

use crate::account::{self, load, now, save};
use crate::covers::{self, EntryModel, Row};
use crate::diary::{self, moment, Diary, Heard, Numbers, Range, Top, COUNTS_AFTER_MS};
use crate::scenes;
use crate::{library, pages, platform, playback, tempo, App, Bar, Controller, Fact, Recap};

const FILE: &str = "listening.json";
/// What came from Spotify, which can be a lot and never changes here.
const ARCHIVE: &str = "listened-before.json";
/// Where Spotify offers all that was ever played.
const REQUEST: &str = "https://www.spotify.com/account/privacy/";
const TOP: usize = 10;
/// A new number each second is not worth writing.
const KEEP: Duration = Duration::from_secs(30);
/// Larger files are not what Spotify sends.
const MOST_BYTES: u64 = 600 * 1024 * 1024;

/// Songs, artists, albums and lists.
type Models = [Rc<EntryModel>; 4];

#[derive(Default)]
struct State {
    diary: Diary,
    /// Of the other devices with the same account.
    others: Vec<Diary>,
    /// What plays, and for how long it was heard already.
    current: (String, u64),
    kept: Option<Instant>,
    range: Range,
    models: Option<Models>,
    best: Option<Rc<EntryModel>>,
    /// Asked for since the start.
    asked: HashSet<String>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Everything that is known, also from other devices. Goes into a backup.
pub fn kept() -> Diary {
    let mut all = STATE.with_borrow(|state| {
        let mut all = state.diary.clone();
        state.others.iter().for_each(|other| all.add_all(other));
        all
    });
    all.merge(load(ARCHIVE));
    all
}

/// What was heard on this device.
pub fn own() -> Diary {
    STATE.with_borrow(|state| state.diary.clone())
}

pub fn set_others(others: Vec<Diary>) {
    STATE.with_borrow_mut(|state| state.others = others);
}

/// Adds to what is not from here, and returns all of that.
pub fn add_to_archive(new: Diary) -> Diary {
    static WRITING: Mutex<()> = Mutex::new(());
    let _one = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut archive: Diary = load(ARCHIVE);
    if new != Diary::default() {
        archive.merge(new);
        save(ARCHIVE, &archive);
    }
    archive
}

/// Adds a backup to what is here. The same one twice changes nothing.
pub fn merge(other: Diary) {
    // Not to the diary of this device, as it may be from several ones.
    add_to_archive(other);
}

/// This was heard for `ms` more. `over` if something else plays now.
pub fn heard(item: &Item, context: &Context, ms: u64, over: bool) {
    if crate::private::active() {
        return;
    }
    let artists = library::links(&item.uri).map_or_else(Vec::new, |links| links.artists);
    STATE.with_borrow_mut(|state| {
        if state.current.0 != item.uri {
            state.current = (item.uri.clone(), 0);
        }
        let before = state.current.1;
        state.current.1 += ms;
        let all = state.current.1;
        let counts = before < COUNTS_AFTER_MS && all >= COUNTS_AFTER_MS;
        // Short ones that ended by themselves were not left.
        let whole = item.duration_ms > 0 && all + 2000 >= item.duration_ms.into();
        let skipped = over && all > 0 && all < COUNTS_AFTER_MS && !whole;
        if over {
            state.current = Default::default();
        }
        if ms == 0 && !skipped {
            return;
        }
        let (day, hour) = moment(now());
        let heard = Heard {
            plays: counts.into(),
            ms,
            skips: skipped.into(),
        };
        state.diary.add(day, item, &artists, heard);
        state.diary.add_time(day, hour, ms, Some(context));
        if over || state.kept.is_none_or(|kept| kept.elapsed() > KEEP) {
            state.kept = Some(Instant::now());
            save(FILE, &state.diary);
        }
    });
}

/// The minutes of the last seven days on which there was music.
pub fn last_days() -> Vec<(i64, u64)> {
    let (today, _) = moment(now());
    STATE.with_borrow(|state| {
        let mut days: BTreeMap<i64, u64> = BTreeMap::new();
        for diary in std::iter::once(&state.diary).chain(&state.others) {
            for (day, heard) in diary.days.range(today - 6..=today) {
                *days.entry(*day).or_default() += heard.values().map(|heard| heard.ms).sum::<u64>();
            }
        }
        let days = days.into_iter();
        days.map(|(day, ms)| (day, ms / 60_000)).collect()
    })
}

/// Before the app may be gone.
pub fn keep() {
    STATE.with_borrow_mut(|state| {
        state.kept = Some(Instant::now());
        save(FILE, &state.diary);
    });
}

fn time(ms: u64) -> String {
    match ms / 60_000 {
        minutes if minutes < 60 => format!("{minutes} min"),
        minutes => format!("{} h {} min", minutes / 60, minutes % 60),
    }
}

fn note(heard: &Heard) -> String {
    let plays = match heard.plays {
        0 => return time(heard.ms),
        1 => "1 play".to_string(),
        plays => format!("{plays} plays"),
    };
    format!("{plays} • {}", time(heard.ms))
}

/// Compares with the largest, and only names so many that they fit.
fn bars(bars: impl IntoIterator<Item = diary::Bar>, names: usize) -> ModelRc<Bar> {
    let bars: Vec<diary::Bar> = bars.into_iter().collect();
    let most = bars.iter().map(|bar| bar.ms).max().unwrap_or(0).max(1);
    let every = bars.len().div_ceil(names.max(1)).max(1);
    let bar = |(index, bar): (usize, diary::Bar)| Bar {
        label: match index % every {
            0 => bar.name.into(),
            _ => SharedString::default(),
        },
        about: bar.about.into(),
        text: time(bar.ms).into(),
        value: bar.ms as f32 / most as f32,
    };
    let bars: Vec<Bar> = bars.into_iter().enumerate().map(bar).collect();
    ModelRc::new(VecModel::from(bars))
}

/// What a time is like, to have an idea of it.
fn image_of(ms: u64) -> String {
    let minutes = ms / 60_000;
    let times = |length: u64, one: &str, many: &str| match minutes / length {
        1 => format!("That is {one}."),
        count => format!("That is {count} {many}."),
    };
    match minutes {
        0..90 => "Every song counts.".into(),
        90..600 => times(90, "one football match", "football matches"),
        600..4320 => times(480, "one long night without sleep", "nights without sleep"),
        _ => times(1440, "a whole day and night", "whole days and nights"),
    }
}

fn percent(part: u64, all: u64) -> String {
    format!("{} %", part * 100 / all.max(1))
}

fn facts(numbers: &Numbers) -> Vec<(String, String)> {
    let (active, days) = numbers.active;
    let mut facts = vec![
        (
            time(numbers.all.ms / u64::from(days.max(1))),
            "a day on average".to_string(),
        ),
        (format!("{active} of {days}"), "days with music".into()),
    ];
    if let Some((day, ms)) = numbers.best {
        let when = library::date_text(day * 24 * 60 * 60);
        facts.push((time(ms), format!("on your best day, {when}")));
    }
    facts.push((
        match numbers.streak.0 {
            1 => "1 day".into(),
            days => format!("{days} days"),
        },
        "in a row at most".into(),
    ));
    facts.push(counted(
        numbers.songs.len(),
        "different song",
        "different songs",
    ));
    let artists = numbers.artists.len();
    facts.push(counted(artists, "different artist", "different artists"));
    let (one, more) = ("song for the first time", "songs for the first time");
    facts.push(counted(numbers.new_songs as usize, one, more));
    let artists = numbers.new_artists as usize;
    facts.push(counted(artists, "new artist", "new artists"));
    let tries = u64::from(numbers.all.plays + numbers.all.skips);
    if tries > 0 {
        let skips = numbers.all.skips.into();
        facts.push((percent(skips, tries), "skipped within 30 s".into()));
    }
    if let (Some(artist), true) = (numbers.artists.first(), numbers.all.ms > 0) {
        let part = percent(artist.heard.ms, numbers.all.ms);
        facts.push((part, format!("is {}", artist.name)));
    }
    facts
}

fn counted(count: usize, one: &str, more: &str) -> (String, String) {
    let name = if count == 1 { one } else { more };
    (count.to_string(), name.to_string())
}

fn library_facts() -> Vec<(String, String)> {
    account::read(|library| {
        let count = |kind: Kind| library.entries.iter().filter(|e| e.kind == kind).count();
        let facts = [
            (library.liked.len(), "liked song", "liked songs"),
            (count(Kind::Playlist), "playlist", "playlists"),
            (count(Kind::Album), "album", "albums"),
            (count(Kind::Artist), "artist followed", "artists followed"),
        ];
        let facts = facts.into_iter().filter(|(count, ..)| *count > 0);
        facts
            .map(|(count, one, more)| counted(count, one, more))
            .collect()
    })
}

fn as_facts(facts: Vec<(String, String)>) -> ModelRc<Fact> {
    let facts = facts.into_iter().map(|(value, label)| Fact {
        value: value.into(),
        label: label.into(),
    });
    ModelRc::new(facts.collect::<VecModel<Fact>>())
}

fn row(top: &Top, kind: Kind) -> Row {
    Row {
        note: match (top.by.as_str(), kind) {
            ("", _) => note(&top.heard),
            (by, _) => format!("{by} • {}", note(&top.heard)),
        },
        entry: Entry {
            uri: top.uri.clone(),
            kind,
            title: top.name.clone(),
            subtitle: top.by.clone(),
            cover_url: top.cover_url.clone().or_else(|| picture(&top.uri)),
            added_at: 0,
        },
        ..Default::default()
    }
}

/// Pictures of artists and lists are known from the library only.
fn picture(uri: &str) -> Option<String> {
    account::read(|library| {
        let mut entries = library.entries.iter();
        entries.find(|entry| entry.uri == uri)?.cover_url.clone()
    })
}

fn show_tempos(recap: &Recap, numbers: &Numbers) {
    /// Beats per minute of a bar.
    const WIDE: f32 = 10.0;
    const FIRST: f32 = 60.0;
    let known = numbers.songs.iter().filter_map(|song| {
        let tempo = tempo::known(&song.uri).filter(|tempo| tempo.bpm > 0.0)?;
        Some((tempo.bpm, song.heard.ms))
    });
    let known: Vec<(f32, u64)> = known.collect();
    let all: u64 = known.iter().map(|(_, ms)| ms).sum();
    if known.len() < 5 || all == 0 {
        recap.set_tempos(ModelRc::default());
        recap.set_tempo(0);
        return;
    }
    let mean = known.iter().map(|(bpm, ms)| bpm * *ms as f32).sum::<f32>() / all as f32;
    recap.set_tempo(mean.round() as i32);
    let count = known.len();
    recap.set_tempo_text(format!("{mean:.0} BPM on average, from {count} songs").into());
    let mut parts = [0; 14];
    for (bpm, ms) in known {
        let part = ((bpm - FIRST) / WIDE).clamp(0.0, 13.0) as usize;
        parts[part] += ms;
    }
    let part = |(index, ms): (usize, u64)| {
        let from = FIRST + index as f32 * WIDE;
        diary::Bar {
            name: format!("{from:.0}"),
            about: format!("{from:.0} to {:.0} BPM", from + WIDE - 1.0),
            ms,
        }
    };
    recap.set_tempos(bars(parts.into_iter().enumerate().map(part), 7));
}

fn show(app: &App) {
    playback::count_heard();
    let recap = app.global::<Recap>();
    let range = STATE.with_borrow(|state| state.range);
    let all = kept();
    let (today, _) = moment(now());
    let numbers = diary::numbers(&all, range, today);
    let (_, range_name) = Range::ALL[Range::ALL.iter().position(|r| r.0 == range).unwrap_or(0)];

    recap.set_empty(numbers.all.ms == 0);
    recap.set_minutes((numbers.all.ms / 60_000) as i32);
    recap.set_time(time(numbers.all.ms).into());
    recap.set_plays(numbers.all.plays as i32);
    recap.set_image_of(image_of(numbers.all.ms).into());
    let compared = numbers.before.filter(|before| *before > 0).map(|before| {
        let (now, before) = (numbers.all.ms as f64, before as f64);
        match ((now / before - 1.0) * 100.0).round() as i64 {
            0 => format!("As much as in the {range_name} before"),
            more if more > 0 => format!("{more} % more than in the {range_name} before"),
            less => format!("{} % less than in the {range_name} before", -less),
        }
    });
    recap.set_compared(compared.unwrap_or_default().into());
    recap.set_days(bars(numbers.bars.clone(), 7));

    let hour = |(hour, ms): (usize, &u64)| diary::Bar {
        name: format!("{hour}:00"),
        about: format!("{hour}:00 to {}:00", (hour + 1) % 24),
        ms: *ms,
    };
    recap.set_hours(bars(numbers.hours.iter().enumerate().map(hour), 4));
    let peak = numbers.hours.iter().enumerate().max_by_key(|(_, ms)| **ms);
    let peak = peak.filter(|(_, ms)| **ms > 0);
    recap.set_peak(
        peak.map_or(String::new(), |(hour, _)| format!("{hour}:00"))
            .into(),
    );
    const DAYS: [&str; 7] = [
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ];
    let weekday = |(name, ms): (&str, u64)| diary::Bar {
        name: name[..3].into(),
        about: name.into(),
        ms,
    };
    recap.set_weekdays(bars(DAYS.into_iter().zip(numbers.weekdays).map(weekday), 7));

    let cells = numbers.calendar.iter().flatten();
    let most = cells.clone().flatten().max().copied().unwrap_or(0).max(1);
    let last = cells.clone().filter(|cell| cell.is_some()).count() as i64 - 1;
    let first = today - last;
    let cell = |(index, ms): (usize, &Option<u64>)| Bar {
        label: SharedString::default(),
        about: library::date_text((first + index as i64) * 24 * 60 * 60).into(),
        text: time(ms.unwrap_or(0)).into(),
        value: ms.map_or(-1.0, |ms| ms as f32 / most as f32),
    };
    let cells: Vec<Bar> = cells.enumerate().map(cell).collect();
    recap.set_weeks(numbers.calendar.len() as i32);
    recap.set_calendar(ModelRc::new(VecModel::from(cells)));
    recap.set_streak(numbers.streak.0 as i32);
    recap.set_streak_now(numbers.streak.1 as i32);
    recap.set_new_songs(numbers.new_songs as i32);
    recap.set_new_artists(numbers.new_artists as i32);
    show_tempos(&recap, &numbers);
    recap.set_character(numbers.character.name().into());
    recap.set_facts(as_facts(facts(&numbers)));
    recap.set_library(as_facts(library_facts()));

    let values = |tops: &[Top]| {
        let size = |top: &Top| top.heard.ms as f32;
        let most = tops.iter().take(TOP).map(size).fold(1.0, f32::max);
        let values: Vec<f32> = tops.iter().take(TOP).map(|top| size(top) / most).collect();
        ModelRc::new(VecModel::from(values))
    };
    recap.set_songs_values(values(&numbers.songs));
    recap.set_artists_values(values(&numbers.artists));
    recap.set_albums_values(values(&numbers.albums));
    recap.set_lists_values(values(&numbers.lists));
    let models = STATE.with_borrow(|state| state.models.clone().zip(state.best.clone()));
    if let Some(([songs, artists, albums, lists], best)) = models {
        let rows = |tops: &[Top], kind: Kind| tops.iter().take(TOP).map(|t| row(t, kind)).collect();
        songs.set(rows(&numbers.songs, Kind::Track));
        artists.set(rows(&numbers.artists, Kind::Artist));
        albums.set(rows(&numbers.albums, Kind::Album));
        lists.set(rows(&numbers.lists, Kind::Playlist));
        let first = |tops: &[Top], kind| tops.first().map(|top| row(top, kind)).unwrap_or_default();
        best.set(vec![
            first(&numbers.songs, Kind::Track),
            first(&numbers.artists, Kind::Artist),
        ]);
    }
    recap.set_cards(ModelRc::new(VecModel::from(cards(
        &numbers,
        recap.get_tempo(),
    ))));
    complete(&numbers);
}

/// Which cards have something to say.
fn cards(numbers: &Numbers, tempo: i32) -> Vec<i32> {
    let has = |card: &i32| match card {
        2 => !numbers.songs.is_empty(),
        3 => numbers.songs.len() > 2,
        4 => !numbers.artists.is_empty(),
        5 => numbers.artists.len() > 2,
        6 => numbers.hours.iter().any(|ms| *ms > 0),
        7 => numbers.streak.0 > 1,
        8 => numbers.new_songs > 0,
        9 => tempo > 0,
        10 => numbers.all.plays >= 10,
        _ => true,
    };
    (0..12).filter(has).collect()
}

/// Asks once for what is missing to show the best ones: covers, names of the
/// artists and tempos. That is at most three requests.
fn complete(numbers: &Numbers) {
    let top = numbers.songs.iter();
    let real = top.filter(|song| Kind::of(&song.uri) == Some(Kind::Track));
    let mut missing: Vec<String> = Vec::new();
    STATE.with_borrow_mut(|state| {
        for song in real.clone().take(Client::DETAILS) {
            let known = state.diary.songs.get(&song.uri);
            let whole = known.is_some_and(|k| !k.artists.is_empty() && k.cover_url.is_some());
            if !whole && state.asked.insert(song.uri.clone()) {
                missing.push(song.uri.clone());
            }
        }
    });
    let wanted = real.take(Client::DETAILS).map(|song| song.uri.clone());
    let wanted: Vec<String> = wanted.collect();
    let artist = numbers.artists.first().filter(|artist| {
        !artist.uri.is_empty()
            && picture(&artist.uri).is_none()
            && STATE.with_borrow(|state| !state.asked.contains(&artist.uri))
    });
    let artist = artist.map(|artist| artist.uri.clone());
    playback::with_controller(|c| {
        if !c.app.upgrade().is_some_and(|app| app.get_signed_in()) {
            return;
        }
        tempo::find(c, wanted, show);
        if let Some(uri) = artist {
            STATE.with_borrow_mut(|state| state.asked.insert(uri.clone()));
            let asked = uri.clone();
            c.worker.ask_kept(
                format!("about {asked}"),
                Duration::from_secs(30 * 24 * 60 * 60),
                move |source| async move { source.about(&asked).await },
                move |_, answer| {
                    let url = answer.ok().and_then(|page| page.cover_url);
                    let best = STATE.with_borrow(|state| state.best.clone());
                    if let (Some(url), Some(best)) = (url, best) {
                        let mut rows = best.rows();
                        if let Some(row) = rows.get_mut(1).filter(|row| row.entry.uri == uri) {
                            row.entry.cover_url = Some(url.clone());
                            best.set(rows);
                        }
                        let models = STATE.with_borrow(|state| state.models.clone());
                        let artists = models.map(|[_, artists, ..]| artists);
                        if let Some(artists) = artists {
                            let mut rows = artists.rows();
                            if let Some(row) = rows.iter_mut().find(|row| row.entry.uri == uri) {
                                row.entry.cover_url = Some(url);
                                artists.set(rows);
                            }
                        }
                    }
                },
            );
        }
        if missing.is_empty() {
            return;
        }
        let jobs: Vec<Job> = missing.iter().filter_map(|uri| Job::of(uri).ok()).collect();
        if jobs.len() != missing.len() {
            return;
        }
        c.worker.ask(
            move |source| async move { source.details(&jobs).await },
            move |app, answer| {
                let Ok(answer) = answer else { return };
                STATE.with_borrow_mut(|state| {
                    for (uri, details) in missing.into_iter().zip(answer) {
                        let Some(details) = details else { continue };
                        let song = state.diary.songs.entry(uri).or_default();
                        song.title = details.known.title;
                        song.artist = details.known.artist;
                        song.album = details.known.album;
                        song.cover_url = details.cover_url;
                        let link = |link: Link| (link.name, link.uri);
                        song.artists = details.artists.into_iter().map(link).collect();
                    }
                    save(FILE, &state.diary);
                });
                show(app);
            },
        );
    });
}

/// All files with songs in what Spotify has sent, or the only one.
fn read_history(path: &Path) -> Result<(Diary, usize), String> {
    let wrong = "this is not a streaming history from Spotify";
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MOST_BYTES {
        return Err("the file is too large".into());
    }
    let (mut diary, mut count) = (Diary::default(), 0);
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut start = [0; 2];
    file.read_exact(&mut start).map_err(|_| wrong)?;
    if start != *b"PK" {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        count += diary::read_history(&bytes, &mut diary).map_err(|_| wrong)?;
    } else {
        let mut files = zip::ZipArchive::new(file).map_err(|_| wrong)?;
        let mut left = MOST_BYTES;
        for index in 0..files.len() {
            let file = files.by_index(index).map_err(|e| e.to_string())?;
            let name = file
                .name()
                .map(|name| name.into_owned())
                .unwrap_or_default();
            let name = name.rsplit('/').next().unwrap_or_default();
            let songs = name.starts_with("Streaming") || name.starts_with("endsong");
            if !songs || !name.ends_with(".json") {
                continue;
            }
            let mut bytes = Vec::new();
            let read = file.take(left).read_to_end(&mut bytes);
            left -= read.map_err(|e| e.to_string())? as u64;
            // There may be files of other kinds next to the songs.
            count += diary::read_history(&bytes, &mut diary).unwrap_or(0);
        }
    }
    if count == 0 {
        return Err(wrong.into());
    }
    Ok((diary, count))
}

fn load_history(c: &Rc<Controller>) {
    let c = c.clone();
    platform::choose_history(move |path| {
        let Some(app) = c.app.upgrade() else { return };
        app.global::<Recap>().set_importing(true);
        // The copy is gone once this returns.
        let own = platform::settings_path().with_file_name("history.new");
        if let Err(e) = std::fs::copy(&path, &own) {
            app.global::<Recap>().set_importing(false);
            return app.set_message(format!("Cannot read the history: {e}").into());
        }
        let read = move || {
            let result = read_history(&own).map(|(new, count)| {
                add_to_archive(new);
                count
            });
            let _ = std::fs::remove_file(own);
            result
        };
        c.worker.handle().blocking(read, |app, result| {
            app.global::<Recap>().set_importing(false);
            match result {
                Ok(count) => {
                    app.set_notice(format!("Added {count} plays").into());
                    crate::look::play(crate::Feel::Done);
                    STATE.with_borrow_mut(|state| state.range = Range::Ever);
                    app.global::<Recap>().set_range(4);
                    show(app);
                }
                Err(e) => app.set_message(format!("Cannot add the history: {e}").into()),
            }
        });
    });
}

/// Saves this part of the window, given as x, y, width and height.
fn keep_picture(c: &Controller, app: &App, place: [f32; 4]) {
    let recap = app.global::<Recap>();
    let place = place.map(|side| side * app.window().scale_factor());
    recap.set_posing(true);
    let picture = app.window().take_snapshot();
    recap.set_posing(false);
    let picture = match picture {
        Ok(picture) => picture,
        Err(e) => return app.set_notice(format!("Could not save the picture: {e}").into()),
    };
    let save = move || -> Result<String, String> {
        let (width, height) = (picture.width(), picture.height());
        let pixels = picture.as_slice().iter().flat_map(|p| [p.r, p.g, p.b]);
        let image = image::RgbImage::from_raw(width, height, pixels.collect());
        let mut image = image.ok_or("no picture")?;
        let [x, y, width, height] = place.map(|side| side.round().max(0.0) as u32);
        let image = image::imageops::crop(&mut image, x, y, width, height).to_image();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode_image(&image)
            .map_err(|e| e.to_string())?;
        platform::save_picture(&jpeg, "My recap")
    };
    c.worker.handle().blocking(save, |app, saved| match saved {
        Ok(place) => {
            app.set_notice(format!("Picture saved to {place}").into());
            crate::look::play(crate::Feel::Done);
        }
        Err(e) => app.set_notice(format!("Could not save the picture: {e}").into()),
    });
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let recap = app.global::<Recap>();
    STATE.with_borrow_mut(|state| {
        state.diary = load(FILE);
        let model = || EntryModel::new(covers::CARD / 2);
        let models = [model(), model(), model(), model()];
        let best = EntryModel::new(640);
        recap.set_songs(ModelRc::from(models[0].clone()));
        recap.set_artists(ModelRc::from(models[1].clone()));
        recap.set_albums(ModelRc::from(models[2].clone()));
        recap.set_lists(ModelRc::from(models[3].clone()));
        recap.set_best(ModelRc::from(best.clone()));
        (state.models, state.best) = (Some(models), Some(best));
    });
    recap.set_grain(scenes::grain());
    recap.set_banner(scenes::waves(4, 160.0, 90.0, 1.0));
    let (weak, start) = (app.as_weak(), Instant::now());
    recap.on_draw(move |card, width, height| {
        if let Some(app) = weak.upgrade() {
            let time = start.elapsed().as_secs_f32();
            let light = scenes::waves(card.max(0) as usize, width, height, time);
            app.global::<Recap>().set_light(light);
        }
    });
    let weak = app.as_weak();
    recap.on_show(move |range| {
        let Some(app) = weak.upgrade() else { return };
        let (range, index) = match Range::ALL.get(range as usize) {
            Some((wanted, _)) => (*wanted, range),
            None => (Range::Month, 1),
        };
        STATE.with_borrow_mut(|state| state.range = range);
        app.global::<Recap>().set_range(index);
        show(&app);
    });
    let (weak, c) = (app.as_weak(), controller.clone());
    recap.on_open(move |entry| {
        let Some(app) = weak.upgrade() else { return };
        // Not everything has a known address.
        if entry.uri == LIKED_SONGS || Kind::of(&entry.uri).is_some() {
            pages::open_entry(&c, &app, &entry);
        }
    });
    let weak = app.as_weak();
    recap.on_request_history(move || {
        if let (Err(e), Some(app)) = (platform::open_url(REQUEST), weak.upgrade()) {
            app.set_message(format!("Cannot open {REQUEST}: {e}").into());
        }
    });
    let c = controller.clone();
    recap.on_load_history(move || load_history(&c));
    let (weak, c) = (app.as_weak(), controller.clone());
    recap.on_keep_picture(move |x, y, width, height| {
        if let Some(app) = weak.upgrade() {
            keep_picture(&c, &app, [x, y, width, height]);
        }
    });
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn says_how_long_it_was() {
        assert_eq!(time(59 * 60_000), "59 min");
        assert_eq!(time(61 * 60_000), "1 h 1 min");
        assert_eq!(image_of(200 * 60_000), "That is 2 football matches.");
        assert_eq!(image_of(1500 * 60_000), "That is 3 nights without sleep.");
        assert_eq!(image_of(4320 * 60_000), "That is 3 whole days and nights.");
    }

    #[test]
    fn reads_the_file_of_spotify() {
        let folder = std::env::temp_dir().join(format!("recap-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("my_spotify_data.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&file).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        let play = r#"[{"ts":"2020-01-02T03:04:05Z","ms_played":60000,
            "master_metadata_track_name":"T","spotify_track_uri":"spotify:track:1"}]"#;
        for (name, text) in [
            ("Spotify Extended Streaming History/ReadMeFirst.pdf", "%PDF"),
            (
                "Spotify Extended Streaming History/Streaming_History_Audio_2020.json",
                play,
            ),
            (
                "Spotify Extended Streaming History/Streaming_History_Video_2020.json",
                "[]",
            ),
        ] {
            zip.start_file(name, options).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let (diary, count) = read_history(&file).unwrap();
        assert_eq!((count, diary.songs.len()), (1, 1));
        std::fs::write(&file, "something else").unwrap();
        assert!(read_history(&file).is_err());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
