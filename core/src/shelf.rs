//! What somebody without Spotify has liked, saved and put together. It is kept
//! in a file here, and moves to Spotify once they sign in there.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::browse::{now, Edit, Entry, Kind, Library, Link};
use crate::folders::{FolderEdit, Folders};
use crate::naming::directory_name;
use crate::uri::LIKED_SONGS;
use crate::{youtube, Client, Collection, Details, Error, Job, Result};

const LIST: &str = "spotify:yt-own:";
/// Pictures of own playlists, which are files next to `local.json`.
const COVER: &str = "local-cover:";
/// As the owner of playlists is called.
const OWNER: &str = "You";
/// Between two searches, as Spotify should not be asked too often.
const PAUSE: Duration = Duration::from_millis(1500);
/// Songs that go into a playlist at once.
const AT_ONCE: usize = 100;
/// So much longer or shorter may the same song be.
const TOLERANCE_MS: u32 = 7000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Song {
    uri: String,
    title: String,
    artist: String,
    album: Option<Link>,
    artists: Vec<Link>,
    duration_ms: u32,
    cover_url: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct List {
    uri: String,
    title: String,
    cover: Option<String>,
    songs: Vec<Song>,
    /// While it moves: the songs on Spotify, and the playlist there.
    found: Vec<String>,
    made: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Shelf {
    /// The latest first.
    liked: Vec<Song>,
    /// Albums, artists, podcasts and playlists of others.
    saved: Vec<Entry>,
    lists: Vec<List>,
    folders: Folders,
    /// Those that Spotify has already.
    moved_folders: Vec<String>,
    /// For the address of the next playlist.
    number: u32,
    /// What Spotify does not have.
    missing: Vec<String>,
}

static SHELF: Mutex<Option<(PathBuf, Shelf)>> = Mutex::new(None);

/// Takes over what is in the file at `path`, where it is kept from now on.
pub fn restore(path: &Path) {
    let shelf = std::fs::read(path).ok();
    let shelf = shelf.and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let new = (path.to_path_buf(), shelf.unwrap_or_default());
    *SHELF.lock().unwrap_or_else(PoisonError::into_inner) = Some(new);
}

fn read<T>(read: impl FnOnce(&Shelf) -> T) -> T {
    let shelf = SHELF.lock().unwrap_or_else(PoisonError::into_inner);
    match &*shelf {
        Some((_, shelf)) => read(shelf),
        None => read(&Shelf::default()),
    }
}

/// Changes nothing if that fails or cannot be saved.
fn change<T>(change: impl FnOnce(&mut Shelf) -> Result<T>) -> Result<T> {
    let mut shelf = SHELF.lock().unwrap_or_else(PoisonError::into_inner);
    let (path, shelf) = shelf.get_or_insert_with(Default::default);
    let mut new = shelf.clone();
    let result = change(&mut new)?;
    if !path.as_os_str().is_empty() {
        let text = serde_json::to_vec(&new).map_err(|e| Error::Other(e.to_string()))?;
        let file = path.with_extension("new");
        std::fs::write(&file, text)?;
        std::fs::rename(file, path)?;
    }
    *shelf = new;
    Ok(result)
}

/// Whether there is something to move.
pub fn is_empty() -> bool {
    read(|shelf| shelf.liked.is_empty() && shelf.saved.is_empty() && shelf.lists.is_empty())
}

pub fn is_own(uri: &str) -> bool {
    uri == LIKED_SONGS || uri.starts_with(LIST)
}

impl List {
    fn shown_cover(&self) -> Option<String> {
        let first = || self.songs.first()?.cover_url.clone();
        self.cover.clone().or_else(first)
    }
}

fn no_list() -> Error {
    Error::Unavailable("This playlist is gone".into())
}

fn list_mut<'a>(shelf: &'a mut Shelf, uri: &str) -> Result<&'a mut List> {
    let mut lists = shelf.lists.iter_mut();
    lists.find(|list| list.uri == uri).ok_or_else(no_list)
}

fn to_song(uri: &str, details: Details) -> Song {
    Song {
        uri: uri.to_string(),
        title: details.known.title,
        artist: details.known.artist,
        album: details.album,
        artists: details.artists,
        duration_ms: details.duration_ms,
        cover_url: details.cover_url,
    }
}

/// Looks up what is not known about a song. May block.
fn song(uri: &str) -> Result<Song> {
    Ok(to_song(uri, youtube::details(&Job::of(uri)?)?))
}

pub fn library() -> Library {
    read(|shelf| {
        let lists = shelf.lists.iter().map(|list| Entry {
            uri: list.uri.clone(),
            kind: Kind::Playlist,
            title: list.title.clone(),
            subtitle: OWNER.into(),
            cover_url: list.shown_cover(),
            added_at: 0,
        });
        Library {
            name: OWNER.into(),
            entries: lists.chain(shelf.saved.iter().cloned()).collect(),
            liked: shelf.liked.iter().map(|song| song.uri.clone()).collect(),
            folders: shelf.folders.clone(),
            ..Default::default()
        }
    })
}

/// The liked songs or a playlist made here, with the details of its songs.
pub fn resolve(uri: &str) -> Result<Collection> {
    let (title, songs, cover_url) = read(|shelf| {
        if uri == LIKED_SONGS {
            return Some(("Liked Songs".to_string(), shelf.liked.clone(), None));
        }
        let list = shelf.lists.iter().find(|list| list.uri == uri)?;
        Some((list.title.clone(), list.songs.clone(), list.shown_cover()))
    })
    .ok_or_else(no_list)?;
    let known = songs.into_iter().filter_map(|song| {
        let known = crate::Known {
            title: song.title,
            artist: song.artist,
            album: song
                .album
                .as_ref()
                .map(|album| album.name.clone())
                .unwrap_or_default(),
            ..Default::default()
        };
        let mut details = youtube::describe(known, song.duration_ms, song.cover_url);
        (details.album, details.artists) = (song.album, song.artists);
        Some((Job::of(&song.uri).ok()?, details))
    });
    let known: Vec<_> = known.collect();
    youtube::remember(&known);
    let folder = directory_name(&title);
    Ok(Collection {
        kind: "Playlist",
        uri: uri.to_string(),
        title,
        artist: OWNER.into(),
        cover_url,
        jobs: known
            .iter()
            .map(|(job, _)| Job {
                subdir: Some(folder.clone()),
                ..job.clone()
            })
            .collect(),
        about: String::new(),
        editable: uri != LIKED_SONGS,
    })
}

fn look_up(uri: &str, kind: Kind) -> Result<Entry> {
    let (title, subtitle, cover_url) = if kind == Kind::Artist {
        let artist = youtube::artist(uri)?;
        (artist.name, String::new(), artist.cover_url)
    } else {
        let list = youtube::resolve(uri)?;
        (list.title, list.artist, list.cover_url)
    };
    Ok(Entry {
        uri: uri.to_string(),
        kind,
        title,
        subtitle,
        cover_url,
        added_at: now(),
    })
}

/// Likes a song, saves or follows something, or takes that back. May block.
pub fn set_saved(uri: &str, saved: bool) -> Result<()> {
    match Kind::of(uri) {
        Some(Kind::Track) => {
            let new = saved.then(|| song(uri)).transpose()?;
            change(|shelf| {
                shelf.liked.retain(|song| song.uri != uri);
                shelf.liked.splice(0..0, new);
                Ok(())
            })
        }
        Some(kind @ (Kind::Album | Kind::Artist | Kind::Podcast | Kind::Playlist))
            if !is_own(uri) =>
        {
            let new = saved.then(|| look_up(uri, kind)).transpose()?;
            change(|shelf| {
                shelf.saved.retain(|old| old.uri != uri);
                if new.is_none() {
                    shelf.folders.inside.remove(uri);
                }
                shelf.saved.splice(0..0, new);
                Ok(())
            })
        }
        Some(Kind::Playlist) if is_own(uri) && !saved => change(|shelf| {
            shelf.lists.retain(|list| list.uri != uri);
            shelf.folders.inside.remove(uri);
            Ok(())
        }),
        _ => Err(Error::Unsupported("Log in to Spotify for this".into())),
    }
}

fn add_list(shelf: &mut Shelf, title: &str, songs: Vec<Song>) -> String {
    shelf.number += 1;
    let uri = format!("{LIST}{}", shelf.number);
    let list = List {
        uri: uri.clone(),
        title: title.to_string(),
        songs,
        ..Default::default()
    };
    shelf.lists.insert(0, list);
    uri
}

pub fn create_playlist(title: &str) -> Result<String> {
    change(|shelf| Ok(add_list(shelf, title, Vec::new())))
}

/// May block.
pub fn edit_playlist(uri: &str, edit: &Edit) -> Result<()> {
    let new = match edit {
        Edit::Add(uris) => uris.iter().map(|uri| song(uri)).collect::<Result<_>>()?,
        _ => Vec::new(),
    };
    change(|shelf| {
        let list = list_mut(shelf, uri)?;
        let songs = &mut list.songs;
        // What the user sees may be older.
        let locate = |songs: &[Song], row: usize, uri: &str| {
            let rows = songs.iter().enumerate();
            rows.filter(|(_, song)| song.uri == uri)
                .map(|(index, _)| index)
                .min_by_key(|index| index.abs_diff(row))
                .ok_or_else(|| Error::Other("This song is no longer in the playlist".into()))
        };
        match edit {
            Edit::Add(_) => songs.extend(new),
            Edit::Remove(row, uri) => {
                songs.remove(locate(songs, *row, uri)?);
            }
            Edit::Move { from, to, uri } => {
                let song = songs.remove(locate(songs, *from, uri)?);
                songs.insert((*to).min(songs.len()), song);
            }
            Edit::Rename(title) => list.title.clone_from(title),
            Edit::Tidy => {
                let mut seen = HashSet::new();
                songs.retain(|song| seen.insert(song.uri.clone()));
            }
            Edit::Picture(_) => {
                return Err(Error::Unsupported("Log in to Spotify for this".into()));
            }
        }
        Ok(())
    })
}

pub fn edit_folders(edit: &FolderEdit) -> Result<()> {
    change(|shelf| {
        shelf.folders.apply(edit);
        Ok(())
    })
}

/// Where the picture with this address is.
fn cover_file(url: &str) -> Option<PathBuf> {
    let name = url.strip_prefix(COVER)?;
    let plain = |c: char| c.is_ascii_digit() || c == '-';
    if name.is_empty() || !name.chars().all(plain) {
        return None;
    }
    let shelf = SHELF.lock().unwrap_or_else(PoisonError::into_inner);
    let folder = shelf.as_ref()?.0.with_file_name("local-covers");
    Some(folder.join(format!("{name}.jpg")))
}

/// The bytes of a picture that is kept here. `None` if it is from elsewhere.
pub(crate) fn cover(url: &str) -> Option<Result<Vec<u8>>> {
    url.starts_with(COVER).then(|| {
        let file = cover_file(url).ok_or_else(|| Error::Other(format!("no picture: {url}")))?;
        Ok(std::fs::read(file)?)
    })
}

/// Gives a playlist another cover. Returns its address.
pub fn set_cover(uri: &str, jpeg: &[u8]) -> Result<String> {
    let number = uri.strip_prefix(LIST).ok_or_else(no_list)?;
    // Another address each time, as pictures are remembered by it.
    let url = format!("{COVER}{number}-{}", now());
    let file = cover_file(&url).ok_or_else(no_list)?;
    std::fs::create_dir_all(file.parent().unwrap_or(Path::new(".")))?;
    std::fs::write(&file, jpeg)?;
    let old = change(|shelf| Ok(list_mut(shelf, uri)?.cover.replace(url.clone())))?;
    forget_cover(old.filter(|old| *old != url));
    Ok(url)
}

fn forget_cover(url: Option<String>) {
    if let Some(file) = url.and_then(|url| cover_file(&url)) {
        let _ = std::fs::remove_file(file);
    }
}

// Moving to Spotify.

/// Words in small letters, without what is in brackets or who sings along.
fn plain(text: &str) -> String {
    let text = text.to_lowercase();
    let ends = [" (", " [", " - ", " feat", " ft."];
    let end = ends.iter().filter_map(|end| text.find(end)).min();
    let text = &text[..end.unwrap_or(text.len())];
    let words = text.split(|c: char| !c.is_alphanumeric());
    let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
    words.join(" ")
}

/// Whether both name somebody in common.
fn same_artist(one: &str, other: &str) -> bool {
    let names = |text: &str| -> Vec<String> {
        let names = text.split([',', '&', ';']).map(plain);
        names.filter(|name| !name.is_empty()).collect()
    };
    let (one, other) = (names(one), names(other));
    one.iter().any(|name| other.contains(name))
}

fn is_same(song: &Song, title: &str, artist: &str, duration_ms: u32) -> bool {
    let near = song.duration_ms == 0 || song.duration_ms.abs_diff(duration_ms) <= TOLERANCE_MS;
    let (one, other) = (plain(&song.title), plain(title));
    near && !one.is_empty() && one == other && same_artist(&song.artist, artist)
}

/// The song on Spotify, if it is there.
async fn find(client: &Client, song: &Song) -> Result<Option<String>> {
    let query = format!("{} {}", plain(&song.title), song.artist);
    let found = search(client, &query).await?;
    let mut tracks = found.tracks.into_iter();
    let same = tracks.find(|(_, details)| {
        let known = &details.known;
        is_same(song, &known.title, &known.artist, details.duration_ms)
    });
    Ok(same.map(|(job, _)| job.uri.to_uri()))
}

/// The same album or artist on Spotify. Its search does not find podcasts.
async fn find_entry(client: &Client, saved: &Entry) -> Result<Option<String>> {
    let same_title = |found: &Entry| plain(&found.title) == plain(&saved.title);
    let found = match saved.kind {
        Kind::Artist => {
            let mut found = search(client, &saved.title).await?.artists.into_iter();
            found.find(same_title)
        }
        Kind::Album => {
            let query = format!("{} {}", plain(&saved.title), saved.subtitle);
            let mut found = search(client, &query).await?.albums.into_iter();
            found.find(|found| same_title(found) && same_artist(&found.subtitle, &saved.subtitle))
        }
        _ => None,
    };
    Ok(found.map(|found| found.uri))
}

async fn search(client: &Client, query: &str) -> Result<crate::browse::Found> {
    tokio::time::sleep(PAUSE).await;
    match client.search(query).await {
        Err(e) if !e.is_rate_limit() && client.is_connected() => {
            log::warn!("a search failed: {e}");
            tokio::time::sleep(PAUSE * 4).await;
            client.search(query).await
        }
        answer => answer,
    }
}

/// Moves everything to Spotify, one after the other. What is done is gone from
/// here, so that this can go on after an error. Returns what Spotify does not
/// have.
pub async fn move_to(client: &Client) -> Result<Vec<String>> {
    // The oldest first, so that they have the same order there.
    while let Some(song) = read(|shelf| shelf.liked.last().cloned()) {
        let there = find(client, &song).await?;
        if let Some(uri) = &there {
            client.set_saved(uri, true).await?;
        }
        change(|shelf| {
            shelf.liked.retain(|liked| liked.uri != song.uri);
            miss(shelf, &song.title, &song.artist, there.is_none());
            Ok(())
        })?;
    }
    while let Some(saved) = read(|shelf| shelf.saved.last().cloned()) {
        if saved.kind == Kind::Playlist {
            take_over(saved).await?;
            continue;
        }
        let there = find_entry(client, &saved).await?;
        if let Some(uri) = &there {
            client.set_saved(uri, true).await?;
        }
        change(|shelf| {
            shelf.saved.retain(|old| old.uri != saved.uri);
            miss(shelf, &saved.title, &saved.subtitle, there.is_none());
            Ok(())
        })?;
    }
    let folders = read(|shelf| shelf.folders.all.clone());
    // New ones go to the top.
    for folder in folders.into_iter().rev() {
        if !read(|shelf| shelf.moved_folders.contains(&folder.uri)) {
            let uri = folder.uri.clone();
            client
                .edit_folders(&FolderEdit::Create { folder, with: None })
                .await?;
            change(|shelf| {
                shelf.moved_folders.push(uri);
                Ok(())
            })?;
        }
    }
    while let Some(list) = read(|shelf| shelf.lists.last().cloned()) {
        move_list(client, list).await?;
    }
    change(|shelf| {
        shelf.folders = Folders::default();
        shelf.moved_folders.clear();
        Ok(std::mem::take(&mut shelf.missing))
    })
}

/// Makes a playlist of others an own one, so that its songs move. One that is
/// gone is only missing.
async fn take_over(saved: Entry) -> Result<()> {
    let uri = saved.uri.clone();
    let asked = tokio::task::spawn_blocking(move || youtube::whole_list(&uri)).await;
    let songs = match asked.map_err(|e| Error::Other(e.to_string()))? {
        Ok((_, songs)) => songs,
        Err(e @ Error::Unavailable(_)) if !youtube::is_blocked(&e) => Vec::new(),
        Err(e) => return Err(e),
    };
    let songs = songs.into_iter();
    let songs = songs.map(|(job, details)| to_song(&job.uri.to_uri(), details));
    change(|shelf| hand_over(shelf, &saved, songs.collect()))
}

fn hand_over(shelf: &mut Shelf, saved: &Entry, songs: Vec<Song>) -> Result<()> {
    shelf.saved.retain(|old| old.uri != saved.uri);
    let folder = shelf.folders.inside.remove(&saved.uri);
    if songs.is_empty() {
        miss(shelf, &saved.title, "", true);
        return Ok(());
    }
    let made = add_list(shelf, &saved.title, songs);
    shelf
        .folders
        .inside
        .extend(folder.map(|folder| (made, folder)));
    Ok(())
}

fn miss(shelf: &mut Shelf, title: &str, artist: &str, missing: bool) {
    if missing {
        shelf.missing.push(match artist {
            "" => title.to_string(),
            artist => format!("{artist} - {title}"),
        });
    }
}

async fn move_list(client: &Client, list: List) -> Result<()> {
    let uri = &list.uri;
    for song in &list.songs {
        let there = find(client, song).await?;
        change(|shelf| {
            miss(shelf, &song.title, &song.artist, there.is_none());
            let list = list_mut(shelf, uri)?;
            list.songs.remove(0);
            list.found.extend(there);
            Ok(())
        })?;
    }
    let made = match list.made {
        Some(made) => made,
        None => {
            let made = client.create_playlist(&list.title).await?;
            change(|shelf| {
                list_mut(shelf, uri)?.made = Some(made.clone());
                Ok(())
            })?;
            made
        }
    };
    loop {
        let next = change(|shelf| {
            let found = &list_mut(shelf, uri)?.found;
            Ok(found.iter().take(AT_ONCE).cloned().collect::<Vec<_>>())
        })?;
        if next.is_empty() {
            break;
        }
        let count = next.len();
        client.edit_playlist(&made, &Edit::Add(next)).await?;
        change(|shelf| {
            list_mut(shelf, uri)?.found.drain(..count);
            Ok(())
        })?;
        tokio::time::sleep(PAUSE).await;
    }
    // Nothing is lost without these, so they are only tried once.
    if let Some(Ok(jpeg)) = list.cover.as_deref().and_then(cover) {
        if let Err(e) = client.set_cover(&made, jpeg).await {
            log::warn!("a cover stays behind: {e}");
        }
    }
    if let Some(folder) = read(|shelf| shelf.folders.inside.get(uri).cloned()) {
        let put = FolderEdit::Put {
            playlist: made,
            folder: Some(folder),
        };
        if let Err(e) = client.edit_folders(&put).await {
            log::warn!("a playlist is not in its folder: {e}");
        }
    }
    change(|shelf| {
        shelf.lists.retain(|moved| moved.uri != *uri);
        shelf.folders.inside.remove(uri);
        Ok(())
    })?;
    forget_cover(list.cover);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str, title: &str) -> Song {
        Song {
            uri: format!("spotify:yt-track:{id}"),
            title: title.into(),
            artist: "Ida & Otto".into(),
            album: None,
            artists: Vec::new(),
            duration_ms: 200_000,
            cover_url: None,
        }
    }

    #[test]
    fn finds_the_same_song() {
        let song = sample("a", "Waves (Official Video)");
        assert!(is_same(&song, "Waves - Remastered 2011", "Ida", 203_000));
        assert!(!is_same(&song, "Waves", "Ida", 260_000), "another version");
        assert!(!is_same(&song, "Waves", "Somebody", 200_000));
        assert!(!is_same(&song, "Wave", "Ida", 200_000));
        assert!(!is_same(&sample("a", "(!)"), "?", "Ida", 200_000));
    }

    #[test]
    fn playlists_of_others_become_own_ones() {
        let entry = |uri: &str| Entry {
            uri: uri.into(),
            kind: Kind::Playlist,
            title: uri.into(),
            subtitle: String::new(),
            cover_url: None,
            added_at: 0,
        };
        let (there, gone) = (entry("spotify:yt-list:VLa"), entry("spotify:yt-list:VLb"));
        let mut shelf = Shelf {
            saved: vec![there.clone(), gone.clone()],
            ..Default::default()
        };
        shelf.folders.inside.insert(there.uri.clone(), "f".into());
        hand_over(&mut shelf, &there, vec![sample("a", "a")]).unwrap();
        hand_over(&mut shelf, &gone, Vec::new()).unwrap();
        assert!(shelf.saved.is_empty());
        assert_eq!(shelf.lists.len(), 1);
        assert_eq!(shelf.folders.inside[&shelf.lists[0].uri], "f");
        assert_eq!(shelf.missing, [gone.title]);
    }

    /// One test, as there is only one shelf.
    #[test]
    fn keeps_and_changes_what_was_saved() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("local.json");
        restore(&path);
        assert!(is_empty());
        let uri = create_playlist("Mine").unwrap();
        change(|shelf| {
            let songs = ["a", "b", "a"].map(|id| sample(id, id));
            list_mut(shelf, &uri)?.songs = songs.to_vec();
            shelf.liked.push(sample("c", "c"));
            Ok(())
        })
        .unwrap();
        restore(&path);
        let ids = || -> Vec<String> {
            let list = resolve(&uri).unwrap();
            list.jobs.iter().map(|job| job.uri.to_id()).collect()
        };
        let a = "spotify:yt-track:a".to_string();
        let to_front = Edit::Move {
            from: 2,
            to: 0,
            uri: a.clone(),
        };
        edit_playlist(&uri, &to_front).unwrap();
        assert_eq!(ids(), ["a", "a", "b"]);
        edit_playlist(&uri, &Edit::Tidy).unwrap();
        edit_playlist(&uri, &Edit::Remove(5, a.clone())).unwrap();
        assert_eq!(ids(), ["b"]);
        assert!(edit_playlist(&uri, &Edit::Remove(0, a)).is_err());
        edit_playlist(&uri, &Edit::Rename("New".into())).unwrap();
        let library = library();
        assert_eq!(library.entries[0].title, "New");
        assert_eq!(library.entries[0].subtitle, library.name);
        assert!(library.liked.contains("spotify:yt-track:c"));
        assert_eq!(resolve(LIKED_SONGS).unwrap().jobs.len(), 1);
        let picture = set_cover(&uri, b"one").unwrap();
        assert_eq!(resolve(&uri).unwrap().cover_url.as_ref(), Some(&picture));
        assert_eq!(cover(&picture).unwrap().unwrap(), b"one");
        assert!(cover("local-cover:../x").unwrap().is_err());
        assert!(cover("https://example.org/1-2").is_none());
        let folder = crate::folders::Folder::new("Calm");
        let with = Some(uri.clone());
        edit_folders(&FolderEdit::Create { folder, with }).unwrap();
        assert_eq!(super::library().folders.inside.len(), 1);
        set_saved("spotify:yt-track:c", false).unwrap();
        set_saved(&uri, false).unwrap();
        assert!(is_empty() && resolve(&uri).is_err());
    }
}
