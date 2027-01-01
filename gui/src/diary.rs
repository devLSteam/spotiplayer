//! What was listened to and when, and what one can say about that. Only
//! numbers; `recap` shows them.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use spotiplayer_core::browse::Link;
use spotiplayer_player::{Context, Item};

const DAY: i64 = 24 * 60 * 60;
/// A song counts once it was heard for so long, as at Spotify.
pub const COUNTS_AFTER_MS: u64 = 30_000;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Song {
    pub title: String,
    pub artist: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub album: String,
    pub cover_url: Option<String>,
    /// Names and addresses.
    pub artists: Vec<(String, String)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Heard {
    pub plays: u32,
    pub ms: u64,
    /// Left before it counted.
    #[serde(skip_serializing_if = "is_zero")]
    pub skips: u32,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(number: &u32) -> bool {
    *number == 0
}

impl Heard {
    fn add(&mut self, other: &Self) {
        self.plays += other.plays;
        self.ms += other.ms;
        self.skips += other.skips;
    }

    fn most(&mut self, other: &Self) {
        self.plays = self.plays.max(other.plays);
        self.ms = self.ms.max(other.ms);
        self.skips = self.skips.max(other.skips);
    }
}

/// What was listened to on each day. Days count from 1970, as they are where
/// the user lives.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Diary {
    pub songs: HashMap<String, Song>,
    pub days: BTreeMap<i64, HashMap<String, Heard>>,
    /// Milliseconds in each hour of these days.
    pub hours: BTreeMap<i64, [u64; 24]>,
    /// Kind and name of the lists that songs were played from.
    pub lists: HashMap<String, (String, String)>,
    pub from: BTreeMap<i64, HashMap<String, u64>>,
}

/// The day and the hour of a moment.
pub fn moment(seconds: i64) -> (i64, usize) {
    let time = Local.timestamp_opt(seconds, 0).earliest();
    let time = time.unwrap_or_else(Local::now).naive_local();
    (
        time.and_utc().timestamp().div_euclid(DAY),
        time.hour() as usize,
    )
}

fn date(day: i64) -> NaiveDate {
    DateTime::from_timestamp(day * DAY, 0)
        .unwrap_or_default()
        .date_naive()
}

impl Diary {
    /// The songs that were heard last, the longest of each day first.
    pub fn latest(&self, count: usize) -> Vec<(&String, &Song)> {
        let mut seen = HashSet::new();
        let days = self.days.values().rev().flat_map(|songs| {
            let mut songs: Vec<_> = songs.iter().filter(|(_, heard)| heard.plays > 0).collect();
            songs.sort_by(|(a, x), (b, y)| y.ms.cmp(&x.ms).then(a.cmp(b)));
            songs
        });
        let songs = days.filter(|(uri, _)| seen.insert(*uri));
        let songs = songs.filter_map(|(uri, _)| self.songs.get_key_value(uri));
        songs.take(count).collect()
    }

    pub fn add(&mut self, day: i64, item: &Item, artists: &[Link], heard: Heard) {
        let song = self.songs.entry(item.uri.clone()).or_default();
        if !item.title.is_empty() {
            song.title.clone_from(&item.title);
            song.artist.clone_from(&item.artist);
        }
        if !item.album.is_empty() {
            song.album.clone_from(&item.album);
        }
        if item.cover_url.is_some() {
            song.cover_url.clone_from(&item.cover_url);
        }
        if !artists.is_empty() {
            let links = artists.iter();
            song.artists = links.map(|a| (a.name.clone(), a.uri.clone())).collect();
        }
        let songs = self.days.entry(day).or_default();
        songs.entry(item.uri.clone()).or_default().add(&heard);
    }

    /// When and from where it was heard.
    pub fn add_time(&mut self, day: i64, hour: usize, ms: u64, context: Option<&Context>) {
        self.hours.entry(day).or_default()[hour.min(23)] += ms;
        let Some(context) = context.filter(|c| !c.uri.is_empty() && !c.title.is_empty()) else {
            return;
        };
        let name = (context.kind.clone(), context.title.clone());
        self.lists.insert(context.uri.clone(), name);
        let from = self.from.entry(day).or_default();
        *from.entry(context.uri.clone()).or_default() += ms;
    }

    /// Adds what was heard on another device.
    pub fn add_all(&mut self, other: &Self) {
        // What both know the same about a day came from one of them.
        let is_new = |day: &i64, songs: &HashMap<String, Heard>| self.days.get(day) != Some(songs);
        let days = other.days.iter().filter(|(day, songs)| is_new(day, songs));
        let new: HashSet<i64> = days.map(|(day, _)| *day).collect();
        for (uri, song) in &other.songs {
            self.songs
                .entry(uri.clone())
                .or_insert_with(|| song.clone());
        }
        for (uri, name) in &other.lists {
            self.lists
                .entry(uri.clone())
                .or_insert_with(|| name.clone());
        }
        for day in new {
            let known = self.days.entry(day).or_default();
            for (uri, heard) in other.days.get(&day).into_iter().flatten() {
                known.entry(uri.clone()).or_default().add(heard);
            }
            if let Some(hours) = other.hours.get(&day) {
                let known = self.hours.entry(day).or_default();
                known.iter_mut().zip(hours).for_each(|(all, ms)| *all += ms);
            }
            let known = self.from.entry(day).or_default();
            for (uri, ms) in other.from.get(&day).into_iter().flatten() {
                *known.entry(uri.clone()).or_default() += ms;
            }
        }
    }

    /// Some weeks each, with what one has to know about them.
    pub fn parts(&self) -> BTreeMap<i64, Self> {
        const PART: i64 = 56;
        let mut parts: BTreeMap<i64, Self> = BTreeMap::new();
        for (day, songs) in &self.days {
            let part = parts.entry(day.div_euclid(PART)).or_default();
            for uri in songs.keys() {
                if let Some(song) = self.songs.get(uri) {
                    part.songs
                        .entry(uri.clone())
                        .or_insert_with(|| song.clone());
                }
            }
            part.days.insert(*day, songs.clone());
        }
        for (day, hours) in &self.hours {
            let part = parts.entry(day.div_euclid(PART)).or_default();
            part.hours.insert(*day, *hours);
        }
        for (day, from) in &self.from {
            let part = parts.entry(day.div_euclid(PART)).or_default();
            for uri in from.keys() {
                if let Some(name) = self.lists.get(uri) {
                    part.lists
                        .entry(uri.clone())
                        .or_insert_with(|| name.clone());
                }
            }
            part.from.insert(*day, from.clone());
        }
        parts
    }

    /// The same one twice changes nothing.
    pub fn merge(&mut self, other: Self) {
        for (uri, song) in other.songs {
            let known = self.songs.entry(uri).or_insert_with(|| song.clone());
            if known.album.is_empty() {
                known.album = song.album;
            }
            if known.cover_url.is_none() {
                known.cover_url = song.cover_url;
            }
            if known.artists.is_empty() {
                known.artists = song.artists;
            }
        }
        for (day, songs) in other.days {
            let known = self.days.entry(day).or_default();
            for (uri, heard) in songs {
                known.entry(uri).or_default().most(&heard);
            }
        }
        for (day, hours) in other.hours {
            let known = self.hours.entry(day).or_default();
            for (known, ms) in known.iter_mut().zip(hours) {
                *known = (*known).max(ms);
            }
        }
        for (uri, name) in other.lists {
            self.lists.entry(uri).or_insert(name);
        }
        for (day, lists) in other.from {
            let known = self.from.entry(day).or_default();
            for (uri, ms) in lists {
                let known = known.entry(uri).or_default();
                *known = (*known).max(ms);
            }
        }
    }
}

/// What to look at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Range {
    Week,
    #[default]
    Month,
    HalfYear,
    Year,
    Ever,
}

impl Range {
    pub const ALL: [(Self, &str); 5] = [
        (Self::Week, "7 days"),
        (Self::Month, "4 weeks"),
        (Self::HalfYear, "6 months"),
        (Self::Year, "12 months"),
        (Self::Ever, "All time"),
    ];

    fn days(self) -> Option<i64> {
        match self {
            Self::Week => Some(7),
            Self::Month => Some(28),
            Self::HalfYear => Some(182),
            Self::Year => Some(364),
            Self::Ever => None,
        }
    }
}

/// How much belongs to something with a name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bar {
    pub name: String,
    /// When it was, in more words.
    pub about: String,
    pub ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Top {
    /// Empty if it is not known.
    pub uri: String,
    pub name: String,
    pub by: String,
    pub cover_url: Option<String>,
    pub heard: Heard,
}

/// What kind of listener somebody is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Character {
    NightOwl,
    EarlyBird,
    Repeater,
    Explorer,
    Loyal,
    Skipper,
    #[default]
    AllRounder,
}

impl Character {
    pub fn name(self) -> &'static str {
        match self {
            Self::NightOwl => "The Night Owl",
            Self::EarlyBird => "The Early Bird",
            Self::Repeater => "The Repeater",
            Self::Explorer => "The Explorer",
            Self::Loyal => "The True Fan",
            Self::Skipper => "The Skipper",
            Self::AllRounder => "The All-Rounder",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Numbers {
    pub all: Heard,
    /// In the same time before; `None` if nothing is known about it.
    pub before: Option<u64>,
    /// The most heard first.
    pub songs: Vec<Top>,
    pub artists: Vec<Top>,
    pub albums: Vec<Top>,
    /// With the kind of the list in `by`.
    pub lists: Vec<Top>,
    pub bars: Vec<Bar>,
    pub hours: [u64; 24],
    /// From Monday.
    pub weekdays: [u64; 7],
    /// Weeks from Monday, the last one is this one; how much there was on each
    /// day, `None` before the beginning and after today.
    pub calendar: Vec<[Option<u64>; 7]>,
    /// Days with music, and how many there are.
    pub active: (u32, u32),
    /// Most days in a row, and how many it is right now.
    pub streak: (u32, u32),
    pub best: Option<(i64, u64)>,
    /// Heard for the first time ever.
    pub new_songs: u32,
    pub new_artists: u32,
    pub character: Character,
}

/// Most weeks in the calendar.
const WEEKS: i64 = 26;

pub fn numbers(diary: &Diary, range: Range, today: i64) -> Numbers {
    let first_ever = diary.days.keys().next().copied().unwrap_or(today);
    let first = range.days().map_or(first_ever, |days| today - days + 1);
    let mut numbers = Numbers::default();

    let mut songs: HashMap<&str, Heard> = HashMap::new();
    let mut daily: BTreeMap<i64, u64> = BTreeMap::new();
    for (day, heard) in &diary.days {
        let ms = heard.values().map(|heard| heard.ms).sum::<u64>();
        if ms > 0 {
            daily.insert(*day, ms);
        }
    }
    for (uri, heard) in diary.days.range(first..=today).flat_map(|(_, day)| day) {
        numbers.all.add(heard);
        songs.entry(uri).or_default().add(heard);
    }
    if let Some(days) = range.days().filter(|_| first_ever < first) {
        numbers.before = Some(daily.range(first - days..first).map(|(_, ms)| ms).sum());
    }

    // Who and what.
    let song = |uri: &str| diary.songs.get(uri);
    let names = |song: &Song| match song.artists.is_empty() {
        true if song.artist.is_empty() => Vec::new(),
        true => vec![(song.artist.clone(), String::new())],
        false => song.artists.clone(),
    };
    let mut artists: HashMap<String, Top> = HashMap::new();
    let mut albums: HashMap<(String, String), Top> = HashMap::new();
    for (uri, heard) in &songs {
        let Some(song) = song(uri) else { continue };
        numbers.songs.push(Top {
            uri: uri.to_string(),
            name: song.title.clone(),
            by: song.artist.clone(),
            cover_url: song.cover_url.clone(),
            heard: *heard,
        });
        let artists_of = names(song);
        if !song.album.is_empty() {
            let by = artists_of.first().map(|a| a.0.clone()).unwrap_or_default();
            let key = (song.album.clone(), by.clone());
            let album = albums.entry(key).or_insert_with(|| Top {
                name: song.album.clone(),
                by,
                ..Default::default()
            });
            album.heard.add(heard);
            if album.cover_url.is_none() {
                album.cover_url.clone_from(&song.cover_url);
            }
        }
        for (name, uri) in artists_of {
            let artist = artists.entry(name.clone()).or_default();
            artist.name = name;
            if !uri.is_empty() {
                artist.uri = uri;
            }
            artist.heard.add(heard);
        }
    }
    numbers.artists = artists.into_values().collect();
    numbers.albums = albums.into_values().collect();
    let mut lists: HashMap<&str, u64> = HashMap::new();
    for (uri, ms) in diary.from.range(first..=today).flat_map(|(_, day)| day) {
        *lists.entry(uri).or_default() += ms;
    }
    let list = |(uri, ms): (&str, u64)| {
        let (kind, name) = diary.lists.get(uri)?.clone();
        Some(Top {
            uri: uri.into(),
            name,
            by: kind,
            heard: Heard {
                ms,
                ..Default::default()
            },
            ..Default::default()
        })
    };
    numbers.lists = lists.into_iter().filter_map(list).collect();
    for tops in [
        &mut numbers.songs,
        &mut numbers.artists,
        &mut numbers.albums,
        &mut numbers.lists,
    ] {
        let rank = |top: &Top| std::cmp::Reverse((top.heard.plays, top.heard.ms));
        tops.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.name.cmp(&b.name)));
    }

    // When.
    for (day, hours) in diary.hours.range(first..=today) {
        let _ = day;
        for (sum, ms) in numbers.hours.iter_mut().zip(hours) {
            *sum += ms;
        }
    }
    for (day, ms) in daily.range(first..=today) {
        numbers.weekdays[date(*day).weekday().num_days_from_monday() as usize] += ms;
        if numbers.best.is_none_or(|(_, most)| *ms > most) {
            numbers.best = Some((*day, *ms));
        }
    }
    numbers.bars = bars(&daily, first, today);
    let monday = today - i64::from(date(today).weekday().num_days_from_monday());
    let weeks = ((monday - first_ever).max(0) / 7 + 2).clamp(8, WEEKS);
    let cell = |day: i64| (day <= today).then(|| daily.get(&day).copied().unwrap_or(0));
    numbers.calendar = (0..weeks)
        .map(|week| monday - (weeks - 1 - week) * 7)
        .map(|monday| std::array::from_fn(|weekday| cell(monday + weekday as i64)))
        .collect();
    let known = first.max(first_ever);
    let active = daily.range(first..=today).count() as u32;
    numbers.active = (active, (today - known + 1).max(0) as u32);
    numbers.streak = streak(&daily, first, today);

    // What was new.
    let mut seen_songs: HashSet<&str> = HashSet::new();
    let mut seen_artists: HashSet<String> = HashSet::new();
    for (day, heard) in diary.days.range(..=today) {
        for uri in heard.keys().filter(|uri| heard[*uri].plays > 0) {
            let new = *day >= first;
            numbers.new_songs += u32::from(seen_songs.insert(uri) && new);
            for (name, _) in song(uri).map(names).unwrap_or_default() {
                numbers.new_artists += u32::from(seen_artists.insert(name) && new);
            }
        }
    }
    numbers.character = character(&numbers, first_ever < first);
    numbers
}

/// By day, week, month or year, so that there are never too many.
fn bars(daily: &BTreeMap<i64, u64>, first: i64, today: i64) -> Vec<Bar> {
    let mut bars: Vec<Bar> = Vec::new();
    let length = today - first + 1;
    let mut last = None;
    for day in first..=today {
        let date = date(day);
        let monday = day - i64::from(date.weekday().num_days_from_monday());
        let (key, name, about) = match length {
            ..=7 => (
                day,
                date.format("%a").to_string(),
                date.format("%A, %-d %b").to_string(),
            ),
            8..=31 => (
                day,
                date.format("%-d").to_string(),
                date.format("%A, %-d %b").to_string(),
            ),
            32..=190 => {
                let week = self::date(monday);
                (
                    monday,
                    week.format("%-d %b").to_string(),
                    week.format("Week of %-d %b").to_string(),
                )
            }
            191..=1100 => {
                let month = i64::from(date.year()) * 12 + i64::from(date.month0());
                (
                    month,
                    date.format("%b").to_string(),
                    date.format("%B %Y").to_string(),
                )
            }
            _ => (
                i64::from(date.year()),
                date.format("%Y").to_string(),
                date.format("%Y").to_string(),
            ),
        };
        if last != Some(key) {
            last = Some(key);
            bars.push(Bar { name, about, ms: 0 });
        }
        if let (Some(bar), Some(ms)) = (bars.last_mut(), daily.get(&day)) {
            bar.ms += ms;
        }
    }
    bars
}

fn streak(daily: &BTreeMap<i64, u64>, first: i64, today: i64) -> (u32, u32) {
    let (mut most, mut now) = (0, 0);
    let mut last = i64::MIN;
    for day in daily.range(first..=today).map(|(day, _)| *day) {
        now = if last.checked_add(1) == Some(day) {
            now + 1
        } else {
            1
        };
        most = most.max(now);
        last = day;
    }
    // Today may still come.
    (most, if last >= today - 1 { now } else { 0 })
}

fn character(numbers: &Numbers, has_past: bool) -> Character {
    let plays = numbers.all.plays;
    if plays < 10 {
        return Character::AllRounder;
    }
    let part = |some: u64, all: u64| some as f32 / all.max(1) as f32;
    let hours: u64 = numbers.hours.iter().sum();
    let between = |range: std::ops::Range<usize>| numbers.hours[range].iter().sum::<u64>();
    let top = |tops: &[Top], count: usize| {
        let plays = tops.iter().take(count).map(|top| top.heard.plays);
        u64::from(plays.sum::<u32>())
    };
    let all = u64::from(plays);
    // How much more than what would be nothing special.
    let mut scores = vec![
        (
            Character::NightOwl,
            part(between(22..24) + between(0..5), hours) / 0.3,
        ),
        (Character::EarlyBird, part(between(5..9), hours) / 0.3),
        (
            Character::Repeater,
            part(top(&numbers.songs, 5), all) / 0.35,
        ),
        (Character::Loyal, part(top(&numbers.artists, 1), all) / 0.35),
        (
            Character::Skipper,
            part(numbers.all.skips.into(), all) / 0.5,
        ),
    ];
    // At the beginning, everything is new.
    if has_past {
        scores.push((
            Character::Explorer,
            part(numbers.new_songs.into(), all) / 0.45,
        ));
    }
    let best = scores.into_iter().max_by(|a, b| a.1.total_cmp(&b.1));
    best.filter(|(_, score)| *score > 1.0)
        .map_or(Character::AllRounder, |(character, _)| character)
}

/// Reads one of the files in what Spotify sends to those who ask for their
/// data. Both kinds are known: the one for all years, and the one for the last.
pub fn read_history(json: &[u8], diary: &mut Diary) -> Result<usize, String> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Play {
        ts: String,
        ms_played: u64,
        master_metadata_track_name: Option<String>,
        master_metadata_album_artist_name: Option<String>,
        master_metadata_album_album_name: Option<String>,
        spotify_track_uri: Option<String>,
        episode_name: Option<String>,
        episode_show_name: Option<String>,
        spotify_episode_uri: Option<String>,
        incognito_mode: Option<bool>,
        #[serde(rename = "endTime")]
        end_time: String,
        #[serde(rename = "msPlayed")]
        ms: u64,
        #[serde(rename = "artistName")]
        artist: String,
        #[serde(rename = "trackName")]
        track: String,
    }
    let plays: Vec<Play> = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    let mut count = 0;
    for play in plays {
        let ms = play.ms_played.max(play.ms);
        let ended = DateTime::parse_from_rfc3339(&play.ts)
            .map(|time| time.timestamp())
            .or_else(|_| {
                chrono::NaiveDateTime::parse_from_str(&play.end_time, "%Y-%m-%d %H:%M")
                    .map(|time| time.and_utc().timestamp())
            });
        let Ok(ended) = ended else { continue };
        // Listened to in private, so it stays private.
        if ms == 0 || play.incognito_mode == Some(true) {
            continue;
        }
        let song = play.spotify_track_uri.zip(play.master_metadata_track_name);
        let episode = play.spotify_episode_uri.zip(play.episode_name);
        let item = if let Some((uri, title)) = song {
            Item {
                uri,
                title,
                artist: play.master_metadata_album_artist_name.unwrap_or_default(),
                album: play.master_metadata_album_album_name.unwrap_or_default(),
                ..Default::default()
            }
        } else if let Some((uri, title)) = episode {
            Item {
                uri,
                title,
                artist: play.episode_show_name.unwrap_or_default(),
                ..Default::default()
            }
        } else if !play.track.is_empty() {
            Item {
                // Without an address, but always the same.
                uri: format!("heard:{}:{}", play.artist, play.track),
                title: play.track,
                artist: play.artist,
                ..Default::default()
            }
        } else {
            continue;
        };
        let counts = ms >= COUNTS_AFTER_MS;
        let heard = Heard {
            plays: u32::from(counts),
            ms,
            skips: u32::from(!counts),
        };
        let (day, hour) = moment(ended - (ms / 1000) as i64);
        diary.add(day, &item, &[], heard);
        diary.add_time(day, hour, ms, None);
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Wednesday.
    const TODAY: i64 = 20_453;

    fn item(uri: &str, artist: &str) -> Item {
        Item {
            uri: uri.into(),
            title: uri.to_uppercase(),
            artist: artist.into(),
            album: format!("{artist}'s"),
            ..Default::default()
        }
    }

    fn link(name: &str) -> Link {
        Link {
            uri: format!("spotify:artist:{name}"),
            name: name.into(),
        }
    }

    #[test]
    fn knows_the_latest_songs() {
        let mut diary = Diary::default();
        for (day, uri, minutes) in [(1, "a", 9), (2, "b", 2), (2, "c", 3), (2, "a", 1)] {
            diary.add(day, &item(uri, "X"), &[], played(minutes));
        }
        let uris = |count| -> Vec<String> {
            let latest = diary.latest(count).into_iter();
            latest.map(|(uri, _)| uri.clone()).collect()
        };
        assert_eq!(uris(9), ["c", "b", "a"]);
        assert_eq!(uris(1), ["c"]);
    }

    fn played(minutes: u64) -> Heard {
        Heard {
            plays: 1,
            ms: minutes * 60_000,
            skips: 0,
        }
    }

    #[test]
    fn sums_up_what_was_heard() {
        let mut diary = Diary::default();
        let both = [link("ada"), link("ben")];
        diary.add(TODAY - 40, &item("a", "ada, ben"), &both, played(1));
        diary.add(TODAY, &item("a", "ada, ben"), &both, played(1));
        diary.add(TODAY, &item("b", "ada"), &both[..1], played(3));
        let skipped = Heard {
            skips: 1,
            ms: 5000,
            plays: 0,
        };
        diary.add(TODAY, &item("c", "cleo"), &[], skipped);
        let names = |tops: &[Top]| tops.iter().map(|t| t.name.clone()).collect::<Vec<_>>();

        let ever = numbers(&diary, Range::Ever, TODAY);
        assert_eq!(
            (ever.all.plays, ever.all.ms, ever.all.skips),
            (3, 305_000, 1)
        );
        assert_eq!(names(&ever.songs), ["A", "B", "C"]);
        assert_eq!(names(&ever.artists), ["ada", "ben", "cleo"]);
        assert_eq!(ever.artists[0].uri, "spotify:artist:ada");
        assert_eq!(ever.before, None);

        let month = numbers(&diary, Range::Month, TODAY);
        assert_eq!(names(&month.songs), ["B", "A", "C"]);
        assert_eq!(month.before, Some(60_000));
        assert_eq!((month.new_songs, month.new_artists), (1, 0));
        assert_eq!(month.active, (1, 28));
        assert_eq!(month.weekdays[2], 245_000);
        assert_eq!((month.bars.len(), month.bars[27].ms), (28, 245_000));

        let json = serde_json::to_vec(&diary).unwrap();
        assert_eq!(serde_json::from_slice::<Diary>(&json).unwrap(), diary);
        // As 2.1 wrote it.
        let old = r#"{"songs":{"x":{"title":"X","artist":"Y","cover_url":null,"artists":[]}},
            "days":{"5":{"x":{"plays":2,"ms":9}}}}"#;
        let old: Diary = serde_json::from_str(old).unwrap();
        assert_eq!(old.days[&5]["x"].plays, 2);
    }

    #[test]
    fn counts_days_in_a_row() {
        let mut diary = Diary::default();
        for ago in [1, 2, 5, 6, 7, 8, 20] {
            diary.add(TODAY - ago, &item("a", "x"), &[], played(ago as u64));
        }
        let found = numbers(&diary, Range::Month, TODAY);
        assert_eq!(found.streak, (4, 2));
        assert_eq!(found.best, Some((TODAY - 20, 20 * 60_000)));
        let last = found.calendar.last().unwrap();
        assert_eq!(last[..2], [Some(120_000), Some(60_000)]);
        assert_eq!(last[2..], [Some(0), None, None, None, None]);
        assert_eq!(found.calendar.len(), 8);
    }

    #[test]
    fn groups_long_times() {
        let mut diary = Diary::default();
        diary.add(TODAY - 4000, &item("a", "x"), &[], played(1));
        let count = |range| numbers(&diary, range, TODAY).bars.len();
        assert_eq!(count(Range::Week), 7);
        assert!((26..=27).contains(&count(Range::HalfYear)));
        assert!((12..=13).contains(&count(Range::Year)));
        assert!((11..=12).contains(&count(Range::Ever)));
        assert_eq!(numbers(&Diary::default(), Range::Ever, TODAY).bars.len(), 1);
    }

    #[test]
    fn knows_who_listens() {
        let mut diary = Diary::default();
        for n in 0..40 {
            let (song, artist) = (format!("s{n}"), format!("a{n}"));
            diary.add(TODAY - n % 9, &item(&song, &artist), &[], played(3));
            diary.add_time(TODAY - n % 9, 12, 180_000, None);
        }
        let of = |diary: &Diary| numbers(diary, Range::Month, TODAY).character;
        assert_eq!(of(&diary), Character::AllRounder);
        let mut owl = diary.clone();
        owl.add_time(TODAY, 23, 180_000 * 40, None);
        assert_eq!(of(&owl), Character::NightOwl);
        for _ in 0..60 {
            diary.add(TODAY, &item("s1", "a1"), &[], played(3));
        }
        let found = of(&diary);
        assert!(matches!(found, Character::Repeater | Character::Loyal));
        let mut curious = diary.clone();
        curious.add(TODAY - 100, &item("old", "old"), &[], played(3));
        assert_ne!(of(&curious), Character::AllRounder);
    }

    #[test]
    fn merges_only_once() {
        let mut diary = Diary::default();
        let context = Context {
            uri: "list".into(),
            kind: "Playlist".into(),
            title: "L".into(),
        };
        diary.add(3, &item("a", "x"), &[], played(1));
        diary.add_time(3, 7, 60_000, Some(&context));
        let backup = diary.clone();
        diary.add(3, &item("a", "x"), &[], played(1));
        diary.add_time(3, 7, 60_000, Some(&context));
        diary.add(4, &item("b", "x"), &[], played(1));
        let before = diary.clone();
        diary.merge(backup.clone());
        assert_eq!(diary, before);
        let mut empty = Diary::default();
        empty.merge(backup.clone());
        assert_eq!(empty, backup);
    }

    #[test]
    fn reads_what_spotify_sends() {
        let long = br#"[
            {"ts":"2021-03-04T10:00:00Z","ms_played":200000,"master_metadata_track_name":"T",
             "master_metadata_album_artist_name":"A","master_metadata_album_album_name":"B",
             "spotify_track_uri":"spotify:track:1","episode_name":null,"incognito_mode":false},
            {"ts":"2021-03-04T10:01:00Z","ms_played":2000,"master_metadata_track_name":"T",
             "master_metadata_album_artist_name":"A","spotify_track_uri":"spotify:track:1"},
            {"ts":"2021-03-04T11:00:00Z","ms_played":90000,"master_metadata_track_name":"S",
             "spotify_track_uri":"spotify:track:2","incognito_mode":true},
            {"ts":"bad","ms_played":1}]"#;
        let mut diary = Diary::default();
        assert_eq!(read_history(long, &mut diary), Ok(2));
        let heard: Vec<_> = diary.days.values().flat_map(HashMap::values).collect();
        assert_eq!(
            (heard[0].plays, heard[0].ms, heard[0].skips),
            (1, 202_000, 1)
        );
        assert_eq!(diary.songs["spotify:track:1"].album, "B");

        let short = br#"[{"endTime":"2024-05-06 07:08","artistName":"A","trackName":"T","msPlayed":60000}]"#;
        assert_eq!(read_history(short, &mut diary), Ok(1));
        assert_eq!(diary.songs["heard:A:T"].title, "T");
        assert!(read_history(b"{}", &mut diary).is_err());
    }
}
