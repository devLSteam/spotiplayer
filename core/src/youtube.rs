//! YouTube Music as a second source: search, the library of an account and the
//! sound. None of this is documented by Google, so any of it may stop to work.
//! The answers are read with care, and what is missing is left out.
//!
//! Songs and lists have addresses like `spotify:yt-track:<id>`, so that they
//! fit wherever those of Spotify do. They are never sent to Spotify.
//!
//! Everything here blocks.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};

use crate::auth::write_secret;
use crate::browse::{now, Entry, Found, Kind, Link};
use crate::naming::directory_name;
use crate::web::{is_token, list, number, text};
use crate::{Collection, Details, Error, Job, Known, Offer, Result};

mod download;
mod pages;

pub use download::download;
pub use pages::{artist, releases};

const TRACK: &str = "spotify:yt-track:";
const EPISODE: &str = "spotify:yt-episode:";
const ALBUM: &str = "spotify:yt-album:";
const LIST: &str = "spotify:yt-list:";
const ARTIST: &str = "spotify:yt-artist:";
const SHOW: &str = "spotify:yt-show:";

/// Shown as the owner of lists from there.
pub const NAME: &str = "YouTube Music";

const SITE: &str = "https://music.youtube.com";
const WEB_VERSION: &str = "1.20261213.16.00";
const WEB_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
/// The app for this system gets addresses that work as they are.
const PLAYER_VERSION: &str = "1.02";
const PLAYER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
    AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
/// AAC in MP4 with 128 kbit/s, which every song has.
const FORMAT: u64 = 140;

/// Only one kind of results.
const SONGS: &str = "EgWKAQIIAWoKEAkQBRAKEAMQBA==";
const ALBUMS: &str = "EgWKAQIYAWoKEAkQChAFEAMQBA==";
const ARTISTS: &str = "EgWKAQIgAWoKEAkQChAFEAMQBA==";
const PODCASTS: &str = "EgWKAQJQAWoKEAkQChAFEAMQBA==";

/// Pages of a list, in case they never end.
const MAX_PAGES: usize = 100;
/// Larger pieces are not sent.
const PIECE: u64 = 1024 * 1024;
/// Files with songs that are kept.
const MAX_FILES: usize = 20;
/// Songs whose details are remembered.
const MAX_KNOWN: usize = 5000;

/// Many use the same address there, so YouTube takes them for a robot.
const BLOCKED: &str = "YouTube blocks this connection. With a VPN, try another server";

/// Whether other songs will not play either.
pub fn is_blocked(error: &Error) -> bool {
    matches!(error, Error::Unavailable(reason) | Error::Other(reason) if reason == BLOCKED)
}

/// Whether this address is from here and not from Spotify.
pub fn is(uri: &str) -> bool {
    uri.starts_with("spotify:yt-")
}

/// The id of a song with this address.
pub fn track_id(uri: &str) -> Option<&str> {
    let id = uri
        .strip_prefix(TRACK)
        .or_else(|| uri.strip_prefix(EPISODE));
    id.filter(|id| is_token(id))
}

/// The page on the website, to share it.
pub fn link(uri: &str) -> Option<String> {
    let id = uri.rsplit(':').next()?;
    Some(match uri {
        _ if track_id(uri).is_some() => format!("{SITE}/watch?v={id}"),
        _ if uri.starts_with(ARTIST) => format!("{SITE}/channel/{id}"),
        _ if uri.starts_with(LIST) => {
            format!(
                "{SITE}/playlist?list={}",
                id.strip_prefix("VL").unwrap_or(id)
            )
        }
        _ if uri.starts_with(ALBUM) || uri.starts_with(SHOW) => format!("{SITE}/browse/{id}"),
        _ => return None,
    })
}

// The account.

/// Not `Debug`, so that it cannot end up in the log.
#[derive(Clone, Serialize, Deserialize)]
struct Session {
    cookie: String,
}

static SESSION: RwLock<Option<Session>> = RwLock::new(None);

fn session() -> Option<Session> {
    let session = SESSION.read().unwrap_or_else(PoisonError::into_inner);
    session.clone()
}

fn set_session(new: Option<Session>) {
    *SESSION.write().unwrap_or_else(PoisonError::into_inner) = new;
}

pub fn is_signed_in() -> bool {
    session().is_some()
}

/// Takes over the sign-in of the last time.
pub fn restore(path: &Path) {
    let saved = std::fs::read(path).ok();
    set_session(saved.and_then(|bytes| serde_json::from_slice(&bytes).ok()));
}

/// Signs in with the cookies that a browser sends to YouTube Music, and keeps
/// them at `path`.
pub fn sign_in(pasted: &str, path: &Path) -> Result<()> {
    let session = Session {
        cookie: tidy_cookie(pasted)?,
    };
    let answer = web("account/account_menu", json!({}), Some(&session))?;
    if find(&answer, "activeAccountHeaderRenderer").is_none() {
        return Err(Error::SignIn(
            "YouTube Music does not accept this cookie".into(),
        ));
    }
    write_secret(path, &session)?;
    set_session(Some(session));
    Ok(())
}

pub fn sign_out(path: &Path) -> Result<()> {
    set_session(None);
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Browsers may copy the name of the header along.
fn tidy_cookie(pasted: &str) -> Result<String> {
    let text = pasted.trim();
    let text = match text.get(..7) {
        Some(name) if name.eq_ignore_ascii_case("cookie:") => text[7..].trim(),
        _ => text,
    };
    let sendable = text.chars().all(|c| c == ' ' || c.is_ascii_graphic());
    if !sendable || secret_of(text).is_none() {
        return Err(Error::SignIn(
            "This is not the cookie of a signed-in YouTube Music".into(),
        ));
    }
    Ok(text.to_string())
}

/// The part of the cookies that requests are signed with.
fn secret_of(cookie: &str) -> Option<&str> {
    let value = |name: &str| {
        let mut all = cookie.split(';').filter_map(|c| c.trim().split_once('='));
        all.find(|(key, _)| *key == name).map(|(_, value)| value)
    };
    value("SAPISID").or_else(|| value("__Secure-3PAPISID"))
}

fn signature(secret: &str, time: i64) -> String {
    let hash = Sha1::digest(format!("{time} {secret} {SITE}"));
    let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("SAPISIDHASH {time}_{hash}")
}

// Asking.

fn unknown() -> Error {
    Error::Other("YouTube Music sent an answer this app does not know".into())
}

fn post(url: &str, headers: &[(&str, &str)], body: &Value) -> Result<Value> {
    let (status, answer) = crate::http::json(url, headers, Some(body))?;
    if !(200..300).contains(&status) {
        return Err(Error::Other(match status {
            401 | 403 if headers.iter().any(|(name, _)| *name == "Cookie") => {
                "YouTube Music wants you to log in again".into()
            }
            403 | 429 => BLOCKED.into(),
            _ => format!("YouTube Music answered with status {status}"),
        }));
    }
    serde_json::from_str(&answer).map_err(|_| unknown())
}

/// Asks as the website does.
fn web(path: &str, mut body: Value, session: Option<&Session>) -> Result<Value> {
    body["context"] = json!({
        "client": { "clientName": "WEB_REMIX", "clientVersion": WEB_VERSION, "hl": "en" },
    });
    let mut headers = vec![
        ("User-Agent", WEB_AGENT),
        ("Origin", SITE),
        ("X-YouTube-Client-Name", "67"),
        ("X-YouTube-Client-Version", WEB_VERSION),
    ];
    let signed;
    if let Some(session) = session {
        signed = signature(secret_of(&session.cookie).unwrap_or_default(), now());
        headers.push(("Cookie", &session.cookie));
        headers.push(("Authorization", &signed));
        headers.push(("X-Goog-AuthUser", "0"));
    }
    let url = format!("{SITE}/youtubei/v1/{path}?prettyPrint=false");
    post(&url, &headers, &body)
}

fn browse(id: &str) -> Result<Value> {
    web("browse", json!({ "browseId": id }), session().as_ref())
}

// Reading the answers. Things lie deep in them, and not always at the same
// place, but their names tell what they are.

/// Everything with this name, in its order.
fn all<'a>(value: &'a Value, name: &str) -> Vec<&'a Value> {
    fn collect<'a>(value: &'a Value, name: &str, found: &mut Vec<&'a Value>) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    if key == name {
                        found.push(value);
                    } else {
                        collect(value, name, found);
                    }
                }
            }
            Value::Array(values) => values.iter().for_each(|v| collect(v, name, found)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    collect(value, name, &mut found);
    found
}

fn find<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    all(value, name).into_iter().next()
}

/// A text, which comes in pieces.
fn words(value: &Value) -> String {
    let runs = list(value, "runs").iter();
    runs.map(|run| text(run, "text")).collect()
}

/// The largest picture. The address says how large it should be.
fn cover(value: &Value) -> Option<String> {
    let url = find(value, "thumbnails")?.as_array()?.last()?["url"].as_str()?;
    if !url.starts_with("https://") {
        return None;
    }
    Some(match url.rsplit_once("=w") {
        Some((picture, _)) => format!("{picture}=w544-h544-l90-rj"),
        None => url.to_string(),
    })
}

/// "3:05" or "1:02:03" in milliseconds.
fn length_ms(text: &str) -> Option<u32> {
    let parts: Vec<&str> = text.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let seconds = parts.iter().try_fold(0u32, |sum, part| {
        sum.checked_mul(60)?.checked_add(part.parse().ok()?)
    })?;
    seconds.checked_mul(1000)
}

fn browse_id(value: &Value) -> Option<&str> {
    let id = value["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str()?;
    is_token(id).then_some(id)
}

/// The address of a list with this id.
fn address(id: &str) -> Option<(String, Kind)> {
    match id {
        _ if id.starts_with("MPREb") => Some((format!("{ALBUM}{id}"), Kind::Album)),
        _ if id.starts_with("VL") => Some((format!("{LIST}{id}"), Kind::Playlist)),
        _ if id.starts_with("MPSP") => Some((format!("{SHOW}{id}"), Kind::Podcast)),
        _ if id.starts_with("UC") => Some((format!("{ARTIST}{id}"), Kind::Artist)),
        _ => None,
    }
}

/// The artists a text leads to.
fn artists_in(text: &Value) -> Vec<Link> {
    let runs = list(text, "runs").iter();
    let links = runs.filter_map(|run| {
        let (uri, _) = address(browse_id(run)?).filter(|(_, kind)| *kind == Kind::Artist)?;
        let name = self::text(run, "text");
        Some(Link { uri, name })
    });
    links.collect()
}

fn row(value: &Value) -> Option<(Job, Details)> {
    let id = value["playlistItemData"]["videoId"].as_str()?;
    let job = Job::of(&format!("{TRACK}{id}"))
        .ok()
        .filter(|_| is_token(id))?;
    let columns: Vec<&Value> = list(value, "flexColumns")
        .iter()
        .map(|column| &column["musicResponsiveListItemFlexColumnRenderer"]["text"])
        .collect();
    let title = words(columns.first()?);
    // "Artist • Album • 3:05", or only the artist.
    let below = columns
        .get(1)
        .map(|column| words(column))
        .unwrap_or_default();
    let mut runs = columns.iter().flat_map(|column| list(column, "runs"));
    let album = runs.find_map(|run| {
        let (uri, _) = address(browse_id(run)?).filter(|(_, kind)| *kind == Kind::Album)?;
        let name = text(run, "text");
        Some(Link { uri, name })
    });
    let beside = find(&value["fixedColumns"], "text").map(words);
    let length = beside
        .iter()
        .map(String::as_str)
        .chain(below.split(" • "))
        .find_map(length_ms);
    let artist = below.split(" • ").next().unwrap_or_default().to_string();
    let known = Known {
        title,
        artist,
        album: album
            .as_ref()
            .map_or(String::new(), |album| album.name.clone()),
        number: words(&value["index"]).parse().ok(),
        ..Default::default()
    };
    let mut details = describe(known, length.unwrap_or_default(), cover(value));
    details.album = album;
    details.artists = columns
        .iter()
        .flat_map(|column| artists_in(column))
        .collect();
    Some((job, details))
}

pub(crate) fn describe(known: Known, duration_ms: u32, cover_url: Option<String>) -> Details {
    Details {
        known,
        duration_ms,
        cover_url,
        offer: Offer {
            formats: Vec::new(),
            duration_ms,
        },
        album: None,
        artists: Vec::new(),
        about: String::new(),
        date: 0,
    }
}

fn rows(value: &Value) -> Vec<(Job, Details)> {
    let songs = all(value, "musicResponsiveListItemRenderer");
    let episodes = all(value, "musicMultiRowListItemRenderer");
    let songs = songs.into_iter().filter_map(row);
    let episodes = episodes.into_iter().filter_map(pages::episode);
    songs.chain(episodes).collect()
}

/// Albums and playlists, as rows of a search or as tiles of the library.
fn entries(value: &Value) -> Vec<Entry> {
    let tile = |tile: &Value| {
        let (uri, kind) = address(browse_id(tile)?)?;
        Some(Entry {
            uri,
            kind,
            title: words(&tile["title"]),
            subtitle: match kind {
                Kind::Artist => String::new(),
                _ => NAME.into(),
            },
            cover_url: cover(&tile["thumbnailRenderer"]),
            added_at: 0,
        })
    };
    let row = |row: &Value| {
        let (uri, kind) = address(browse_id(row)?)?;
        let columns = all(&row["flexColumns"], "text");
        let texts: Vec<String> = columns
            .into_iter()
            .filter(|text| text.is_object())
            .map(words)
            .collect();
        // "Album • Artist • 2001"
        let below = texts.get(1).map_or("", String::as_str);
        Some(Entry {
            uri,
            kind,
            title: texts.first()?.clone(),
            subtitle: match kind {
                Kind::Artist => String::new(),
                Kind::Podcast => below.to_string(),
                _ => below.split(" • ").nth(1).unwrap_or(NAME).to_string(),
            },
            cover_url: cover(&row["thumbnail"]),
            added_at: 0,
        })
    };
    let tiles = all(value, "musicTwoRowItemRenderer");
    let rows = all(value, "musicResponsiveListItemRenderer");
    tiles
        .into_iter()
        .filter_map(tile)
        .chain(rows.into_iter().filter_map(row))
        .collect()
}

/// What leads to the next page, written in one of two ways.
fn next_page(value: &Value) -> Option<String> {
    let new = find(value, "continuationCommand").map(|next| &next["token"]);
    let old = || find(value, "nextContinuationData").map(|next| &next["continuation"]);
    new.or_else(old)?.as_str().map(str::to_string)
}

/// Goes through a list and the pages after it.
fn each_page(first: &Value, mut read: impl FnMut(&Value)) -> Result<()> {
    read(first);
    let mut next = next_page(first);
    for _ in 1..MAX_PAGES {
        let Some(token) = next else { break };
        let asked = json!({ "continuation": token });
        let answer = web("browse", asked, session().as_ref())?;
        let page = match &answer["onResponseReceivedActions"] {
            Value::Null => &answer["continuationContents"],
            page => page,
        };
        read(page);
        next = next_page(page).filter(|next| *next != token);
    }
    Ok(())
}

// What the app wants to know.

/// What was seen of songs, as lists tell all of it at once.
static KNOWN: LazyLock<Mutex<HashMap<String, Details>>> = LazyLock::new(Mutex::default);

fn known() -> MutexGuard<'static, HashMap<String, Details>> {
    KNOWN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An album tells more of its songs than a search. Files are named after that,
/// so it must not get lost.
fn keep_more(new: &mut Details, old: Details) {
    new.known.number = new.known.number.or(old.known.number);
    new.known.disc = new.known.disc.or(old.known.disc);
    if new.known.album_artist.is_empty() {
        new.known.album_artist = old.known.album_artist;
    }
    if new.album.is_none() {
        (new.album, new.known.album) = (old.album, old.known.album);
    }
    if new.duration_ms == 0 {
        new.duration_ms = old.duration_ms;
        new.offer = old.offer;
    }
}

pub(crate) fn remember(songs: &[(Job, Details)]) {
    let mut known = known();
    if known.len() > MAX_KNOWN {
        known.clear();
    }
    for (job, details) in songs {
        let uri = job.uri.to_uri();
        let mut new = details.clone();
        if let Some(old) = known.remove(&uri) {
            keep_more(&mut new, old);
        }
        known.insert(uri, new);
    }
}

pub fn search(query: &str) -> Result<Found> {
    let session = session();
    let ask = |what: &str| {
        let body = json!({ "query": query, "params": what });
        web("search", body, session.as_ref())
    };
    let kinds = [SONGS, ARTISTS, ALBUMS, PODCASTS];
    let ask = &ask;
    let [songs, artists, albums, podcasts] = std::thread::scope(|scope| {
        kinds
            .map(|kind| scope.spawn(move || ask(kind)))
            .map(|asked| asked.join().unwrap_or_else(|_| Err(unknown())))
    });
    let tracks = rows(&songs?);
    remember(&tracks);
    let only = |answer: Value, kind: Kind| {
        let mut found = entries(&answer);
        found.retain(|entry| entry.kind == kind);
        found
    };
    Ok(Found {
        tracks,
        artists: only(artists?, Kind::Artist),
        albums: only(albums?, Kind::Album),
        podcasts: only(podcasts?, Kind::Podcast),
    })
}

/// Playlists and albums of the account. The songs it likes are a playlist.
pub fn library() -> Result<Vec<Entry>> {
    let mut found: Vec<Entry> = Vec::new();
    for page in ["FEmusic_liked_playlists", "FEmusic_liked_albums"] {
        let answer = browse(page)?;
        if find(&answer, "signInEndpoint").is_some() {
            return Err(Error::SignIn("YouTube Music has logged you out".into()));
        }
        let Some(grid) = find(&answer, "gridRenderer") else {
            continue;
        };
        each_page(grid, |page| found.extend(entries(page)))?;
    }
    Ok(found)
}

/// Looks up a song, an album or a playlist.
pub fn resolve(uri: &str) -> Result<Collection> {
    if track_id(uri).is_some() {
        let job = Job::of(uri)?;
        let details = details(&job)?;
        return Ok(Collection {
            kind: "Track",
            uri: uri.to_string(),
            title: details.known.title,
            artist: details.known.artist,
            cover_url: details.cover_url,
            jobs: vec![job],
            about: String::new(),
            editable: false,
        });
    }
    let (mut found, songs) = whole_list(uri)?;
    remember(&songs);
    // Where downloads of it go.
    let (folder, numbered) = match uri.starts_with(ALBUM) {
        true => (format!("{} - {}", found.artist, found.title), true),
        false => (found.title.clone(), false),
    };
    let folder = directory_name(&folder);
    for job in &mut found.jobs {
        job.subdir = Some(folder.clone());
        job.numbered = numbered;
        job.cover_url = found.cover_url.clone().filter(|_| numbered);
    }
    Ok(found)
}

/// An album or a playlist with the details of its songs.
pub(crate) fn whole_list(uri: &str) -> Result<(Collection, Vec<(Job, Details)>)> {
    let id = uri.strip_prefix(ALBUM).or_else(|| uri.strip_prefix(LIST));
    let id = id.or_else(|| uri.strip_prefix(SHOW));
    let id = id
        .filter(|id| is_token(id))
        .ok_or_else(|| Error::Unsupported(format!("cannot open {uri}")))?;
    read_list(uri, &browse(id)?)
}

fn read_list(uri: &str, answer: &Value) -> Result<(Collection, Vec<(Job, Details)>)> {
    let (album, show) = (uri.starts_with(ALBUM), uri.starts_with(SHOW));
    let head = find(answer, "musicResponsiveHeaderRenderer").ok_or_else(unknown)?;
    let title = words(&head["title"]);
    let artist = match words(&head["straplineTextOne"]) {
        name if name.is_empty() => {
            let owner = head["facepile"]["avatarStackViewModel"]["text"]["content"].as_str();
            owner.unwrap_or(NAME).to_string()
        }
        name => name,
    };
    let cover_url = cover(&head["thumbnail"]);
    let mut songs = Vec::new();
    // Below may be suggestions, which do not belong to the list.
    let shelf = match album || show {
        true => "musicShelfRenderer",
        false => "musicPlaylistShelfRenderer",
    };
    if let Some(shelf) = find(answer, shelf) {
        each_page(shelf, |page| songs.extend(rows(page)))?;
    }
    if show {
        for (_, details) in &mut songs {
            details.known.artist.clone_from(&title);
            details.album = Some(Link {
                uri: uri.to_string(),
                name: title.clone(),
            });
        }
    }
    if album {
        let artists = artists_in(&head["straplineTextOne"]);
        // Its rows leave out what is the same for all.
        for (_, details) in &mut songs {
            let known = &mut details.known;
            if known.artist.is_empty() {
                known.artist.clone_from(&artist);
            }
            known.album.clone_from(&title);
            known.album_artist.clone_from(&artist);
            details.cover_url.clone_from(&cover_url);
            if details.artists.is_empty() {
                details.artists.clone_from(&artists);
            }
            details.album = Some(Link {
                uri: uri.to_string(),
                name: title.clone(),
            });
        }
    }
    let about = find(&head["description"], "description").map(words);
    let found = Collection {
        kind: match (album, show) {
            (true, _) => "Album",
            (_, true) => "Podcast",
            _ => "Playlist",
        },
        uri: uri.to_string(),
        title,
        artist,
        cover_url,
        jobs: songs.iter().map(|(job, _)| job.clone()).collect(),
        about: about.unwrap_or_default(),
        editable: false,
    };
    Ok((found, songs))
}

pub fn details(job: &Job) -> Result<Details> {
    let uri = job.uri.to_uri();
    if let Some(details) = known().get(&uri) {
        return Ok(details.clone());
    }
    let id = track_id(&uri).ok_or_else(|| Error::Unsupported(format!("cannot open {uri}")))?;
    let answer = player(id)?;
    let video = &answer["videoDetails"];
    let artist = text(video, "author");
    let title = Known {
        title: text(video, "title"),
        artist: artist
            .strip_suffix(" - Topic")
            .unwrap_or(&artist)
            .to_string(),
        ..Default::default()
    };
    let length = number(video, "lengthSeconds") as u32;
    let details = describe(title, length.saturating_mul(1000), cover(video));
    // A list that was read in the meantime tells more.
    Ok(known().entry(uri).or_insert(details).clone())
}

// The sound.

/// Who asks, given out by YouTube. Without it, there is no sound.
static VISITOR: Mutex<Option<String>> = Mutex::new(None);

fn forget_visitor() {
    *VISITOR.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

fn visitor() -> Result<String> {
    let mut visitor = VISITOR.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(visitor) = &*visitor {
        return Ok(visitor.clone());
    }
    let answer = web("visitor_id", json!({}), None)?;
    let new = answer["responseContext"]["visitorData"].as_str();
    let new = new.ok_or_else(unknown)?.to_string();
    *visitor = Some(new.clone());
    Ok(new)
}

/// Why a song does not play, or nothing if it does.
fn refusal(state: &Value) -> Option<String> {
    if state["status"] == "OK" {
        return None;
    }
    let reason = text(state, "reason");
    Some(match reason.as_str() {
        "" => "This song cannot be played".into(),
        reason if reason.contains("not a bot") => BLOCKED.into(),
        reason => format!("YouTube Music: {reason}"),
    })
}

fn player(id: &str) -> Result<Value> {
    match ask_player(id) {
        // As somebody new, there may be more luck.
        Err(Error::Unavailable(reason)) if reason == BLOCKED => ask_player(id),
        answer => answer,
    }
}

fn ask_player(id: &str) -> Result<Value> {
    let visitor = visitor()?;
    let body = json!({
        "context": { "client": {
            "clientName": "VISIONOS",
            "clientVersion": PLAYER_VERSION,
            "deviceMake": "Apple",
            "deviceModel": "RealityDevice17,1",
            "osName": "visionOS",
            "osVersion": "26.5.23O471",
            "hl": "en",
            "visitorData": visitor,
        } },
        "videoId": id,
    });
    let headers = [
        ("User-Agent", PLAYER_AGENT),
        ("X-YouTube-Client-Name", "101"),
        ("X-YouTube-Client-Version", PLAYER_VERSION),
        ("X-Goog-Visitor-Id", visitor.as_str()),
    ];
    let url = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
    let answer = post(url, &headers, &body)?;
    if let Some(reason) = refusal(&answer["playabilityStatus"]) {
        forget_visitor();
        return Err(Error::Unavailable(reason));
    }
    Ok(answer)
}

/// The address of the sound and how many bytes it has.
fn sound(answer: &Value) -> Option<(&str, u64)> {
    let formats = list(&answer["streamingData"], "adaptiveFormats");
    let mut fitting = formats.iter().filter(|format| format["itag"] == FORMAT);
    // Videos may be there in several languages.
    let own = fitting
        .clone()
        .find(|format| format["audioTrack"]["audioIsDefault"] == true);
    let format = own.or_else(|| fitting.next())?;
    let url = format["url"].as_str()?;
    let size = number(format, "contentLength");
    (url.starts_with("https://") && size > 0).then_some((url, size))
}

/// Opens the sound of a song, which is loaded into `folder` first.
pub fn open(id: &str, folder: &Path) -> Result<File> {
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    if !is_token(id) {
        return Err(Error::Unsupported(format!("not a song: {id}")));
    }
    let path = folder.join(format!("{id}.m4a"));
    if let Ok(file) = File::open(&path) {
        return Ok(file);
    }
    std::fs::create_dir_all(folder)?;
    make_room(folder);
    // The same song may be loaded twice at once.
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let part = folder.join(format!("{id}.{number}.part"));
    let loaded = load(id, &part, |_, _| Ok(())).and_then(|_| Ok(std::fs::rename(&part, &path)?));
    loaded.inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })?;
    Ok(File::open(&path)?)
}

/// Loads the sound of a song into a file, and tells how much is there of how
/// much. Returns its size.
fn load(id: &str, part: &Path, tell: impl Fn(u64, u64) -> Result<()>) -> Result<u64> {
    let load = || -> Result<u64> {
        let answer = player(id)?;
        let none = || Error::Unavailable("YouTube Music has no sound for this song".into());
        let (url, size) = sound(&answer).ok_or_else(none)?;
        let mut file = File::create(part)?;
        let mut done = 0;
        while done < size {
            tell(done, size)?;
            let end = size.min(done + PIECE);
            let piece = crate::http::piece(url, PLAYER_AGENT, done, end)?;
            let piece = piece.ok_or_else(|| Error::Other(BLOCKED.into()))?;
            file.write_all(&piece)?;
            done = end;
        }
        Ok(size)
    };
    match load() {
        // The address only works for the connection that asked for it, which
        // changes when a VPN is turned on or off. Sometimes it just fails.
        Err(Error::Other(e)) => {
            log::info!("loading {id} again: {e}");
            forget_visitor();
            load()
        }
        loaded => loaded,
    }
}

/// Removes the oldest files, also those of an attempt that was cut off.
fn make_room(folder: &Path) {
    let Ok(files) = std::fs::read_dir(folder) else {
        return;
    };
    let mut files: Vec<(SystemTime, _)> = files
        .flatten()
        .filter_map(|file| Some((file.metadata().ok()?.modified().ok()?, file.path())))
        .collect();
    files.sort();
    let excess = (files.len() + 1).saturating_sub(MAX_FILES);
    for (_, path) in files.into_iter().take(excess) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_does_not_forget_the_number() {
        let job = Job::of("spotify:yt-track:keeps_number").unwrap();
        let known = |number, title: &str| Known {
            number,
            title: title.into(),
            ..Default::default()
        };
        remember(&[(job.clone(), describe(known(Some(3), "Old"), 1000, None))]);
        remember(&[(job.clone(), describe(known(None, "New"), 0, None))]);
        let details = details(&job).unwrap();
        assert_eq!((details.known.number, details.duration_ms), (Some(3), 1000));
        assert_eq!(details.known.title, "New");
    }

    #[test]
    fn tells_why_a_song_does_not_play() {
        let state = |status, reason| json!({ "status": status, "reason": reason });
        assert_eq!(refusal(&state("OK", "")), None);
        let bot = state(
            "LOGIN_REQUIRED",
            "Sign in to confirm you\u{2019}re not a bot",
        );
        assert_eq!(refusal(&bot).unwrap(), BLOCKED);
        let age = refusal(&state("LOGIN_REQUIRED", "Sign in to confirm your age"));
        assert_eq!(age.unwrap(), "YouTube Music: Sign in to confirm your age");
    }

    fn run(text: &str, id: &str) -> Value {
        json!({ "text": text, "navigationEndpoint": { "browseEndpoint": { "browseId": id } } })
    }

    fn song(columns: Value) -> Value {
        let columns: Vec<Value> = columns
            .as_array()
            .unwrap()
            .iter()
            .map(|runs| json!({ "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": runs } } }))
            .collect();
        json!({ "musicResponsiveListItemRenderer": {
            "flexColumns": columns,
            "playlistItemData": { "videoId": "a-B_1" },
            "thumbnail": { "thumbnails": [{ "url": "https://x/p=w60-h60-l90-rj" }] },
        } })
    }

    #[test]
    fn addresses_survive_as_jobs() {
        let uri = "spotify:yt-track:a-B_1";
        let job = Job::of(uri).unwrap();
        assert_eq!(job.uri.to_uri(), uri);
        assert!(!job.uri.is_playable(), "Spotify must not be asked for it");
        let text = serde_json::to_string(&job).unwrap();
        let job: Job = serde_json::from_str(&text).unwrap();
        assert_eq!(job.uri.to_uri(), uri);
        assert!(is(uri) && !is("spotify:track:1"));
        assert_eq!(track_id(uri), Some("a-B_1"));
        assert_eq!(track_id("spotify:yt-track:../x"), None);
        assert_eq!(Kind::of(uri), Some(Kind::Track));
        assert_eq!(
            link("spotify:yt-list:VLPL1").unwrap(),
            "https://music.youtube.com/playlist?list=PL1"
        );
    }

    #[test]
    fn reads_songs() {
        let below = json!([
            { "text": "Ida" }, { "text": " • " }, run("Sea", "MPREb_1"),
            { "text": " • " }, { "text": "3:05" },
        ]);
        let value = song(json!([[{ "text": "Waves" }], below]));
        let (job, details) = rows(&value).remove(0);
        assert_eq!(job.uri.to_uri(), "spotify:yt-track:a-B_1");
        assert_eq!(details.known.title, "Waves");
        assert_eq!(details.known.artist, "Ida");
        assert_eq!(details.album.unwrap().uri, "spotify:yt-album:MPREb_1");
        assert_eq!(details.duration_ms, 185_000);
        assert_eq!(details.cover_url.unwrap(), "https://x/p=w544-h544-l90-rj");
    }

    #[test]
    fn fills_in_the_rows_of_albums() {
        let answer = json!({
            "header": { "musicResponsiveHeaderRenderer": {
                "title": { "runs": [{ "text": "Sea" }] },
                "straplineTextOne": { "runs": [{ "text": "Ida" }] },
            } },
            "musicShelfRenderer": { "contents": [song(json!([[{ "text": "Waves" }], []]))] },
            "other": song(json!([[{ "text": "Suggested" }]])),
        });
        let (found, songs) = read_list("spotify:yt-album:MPREb_1", &answer).unwrap();
        assert_eq!((found.kind, found.jobs.len()), ("Album", 1));
        assert_eq!(songs[0].1.known.artist, "Ida");
        assert_eq!(songs[0].1.known.album, "Sea");
    }

    #[test]
    fn reads_tiles_and_pages() {
        let mut tile = run("", "VLPL1");
        tile["title"] = json!({ "runs": [{ "text": "Mine" }] });
        // One that makes a new playlist leads nowhere.
        let new = json!({ "musicTwoRowItemRenderer": { "title": {} } });
        let grid = json!({ "items": [new, { "musicTwoRowItemRenderer": tile }] });
        let found = entries(&grid);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].uri, "spotify:yt-list:VLPL1");
        assert_eq!(found[0].title, "Mine");
        for page in [
            json!([{ "continuationCommand": { "token": "t" } }]),
            json!({ "nextContinuationData": { "continuation": "t" } }),
        ] {
            assert_eq!(next_page(&page).as_deref(), Some("t"));
        }
        assert_eq!(next_page(&grid), None);
    }

    #[test]
    fn picks_the_sound_in_the_own_language() {
        let format = |url: &str, own: bool| {
            json!({ "itag": 140, "url": url, "contentLength": "9",
                "audioTrack": { "audioIsDefault": own } })
        };
        let formats = [format("https://dub", false), format("https://own", true)];
        let answer = json!({ "streamingData": { "adaptiveFormats": formats } });
        assert_eq!(sound(&answer), Some(("https://own", 9)));
        assert_eq!(sound(&json!({})), None);
    }

    #[test]
    fn takes_only_cookies_of_an_account() {
        let cookie = "SID=1; SAPISID=secret";
        assert_eq!(
            tidy_cookie(&format!(" Cookie: {cookie}\n")).unwrap(),
            cookie
        );
        for bad in ["", "SID=1", "SAPISID=a\nX: 1", "ä"] {
            let error = tidy_cookie(bad).unwrap_err().to_string();
            assert!(bad.is_empty() || !error.contains(bad), "{error}");
        }
        // As `printf '1 secret https://music.youtube.com' | sha1sum` says.
        assert_eq!(
            signature("secret", 1),
            "SAPISIDHASH 1_5c1a23f2fa849fc88036fde98c6984531df9cbc9"
        );
    }

    #[test]
    fn reads_lengths() {
        assert_eq!(length_ms("1:02:03"), Some(3_723_000));
        for text in ["", "2001", "a:b", "99999999:00:00"] {
            assert_eq!(length_ms(text), None, "{text}");
        }
    }

    /// Asks YouTube: `cargo test -p spotiplayer-core youtube -- --ignored`
    #[test]
    #[ignore]
    fn works_with_the_real_thing() {
        let found = search("daft punk discovery").unwrap();
        assert!(!found.tracks.is_empty() && !found.albums.is_empty());
        let album = resolve(&found.albums[0].uri).unwrap();
        assert!(album.jobs.len() > 5, "{album:?}");
        let song = details(&album.jobs[0]).unwrap();
        assert!(song.duration_ms > 0 && !song.known.artist.is_empty());
        // Other tests need the first one.
        known().remove(&album.jobs[1].uri.to_uri());
        assert!(!details(&album.jobs[1]).unwrap().known.title.is_empty());
        // Has more than one page.
        let long = resolve("spotify:yt-list:VLPL55713C70BA91BD6E").unwrap();
        assert!(long.jobs.len() > 100, "{}", long.jobs.len());
        let folder = tempfile::tempdir().unwrap();
        let uri = album.jobs[0].uri.to_uri();
        let file = open(track_id(&uri).unwrap(), folder.path()).unwrap();
        assert!(file.metadata().unwrap().len() > 1024 * 1024);
    }
}
