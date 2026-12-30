//! What somebody without Spotify has liked, saved and put together. It is kept
//! in a file here, and moves to Spotify once they sign in there.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::browse::{now, Edit, Entry, Kind, Library};
use crate::uri::LIKED_SONGS;
use crate::{youtube, Client, Collection, Details, Error, Job, Result};

const LIST: &str = "spotify:yt-own:";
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
    album: String,
    duration_ms: u32,
    cover_url: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct List {
    uri: String,
    title: String,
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
    albums: Vec<Entry>,
    lists: Vec<List>,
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
    read(|shelf| shelf.liked.is_empty() && shelf.albums.is_empty() && shelf.lists.is_empty())
}

pub fn is_own(uri: &str) -> bool {
    uri == LIKED_SONGS || uri.starts_with(LIST)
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
        album: details.known.album,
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
            cover_url: list.songs.first().and_then(|song| song.cover_url.clone()),
            added_at: 0,
        });
        Library {
            name: OWNER.into(),
            entries: lists.chain(shelf.albums.iter().cloned()).collect(),
            liked: shelf.liked.iter().map(|song| song.uri.clone()).collect(),
            ..Default::default()
        }
    })
}

/// The liked songs or a playlist made here, with the details of its songs.
pub fn resolve(uri: &str) -> Result<Collection> {
    let (title, songs) = read(|shelf| {
        if uri == LIKED_SONGS {
            return Some(("Liked Songs".to_string(), shelf.liked.clone()));
        }
        let list = shelf.lists.iter().find(|list| list.uri == uri)?;
        Some((list.title.clone(), list.songs.clone()))
    })
    .ok_or_else(no_list)?;
    let cover_url = songs.first().and_then(|song| song.cover_url.clone());
    let known = songs.into_iter().filter_map(|song| {
        let known = crate::Known {
            title: song.title,
            artist: song.artist,
            album: song.album,
            ..Default::default()
        };
        let details = youtube::describe(known, song.duration_ms, song.cover_url);
        Some((Job::of(&song.uri).ok()?, details))
    });
    let known: Vec<_> = known.collect();
    youtube::remember(&known);
    Ok(Collection {
        kind: "Playlist",
        uri: uri.to_string(),
        title,
        artist: OWNER.into(),
        cover_url: cover_url.filter(|_| uri != LIKED_SONGS),
        jobs: known.iter().map(|(job, _)| job.clone()).collect(),
        about: String::new(),
        editable: uri != LIKED_SONGS,
    })
}

/// Likes a song, saves an album, or takes that back. May block.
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
        Some(Kind::Album) => {
            let new = saved.then(|| youtube::resolve(uri)).transpose()?;
            let new = new.map(|album| Entry {
                uri: uri.to_string(),
                kind: Kind::Album,
                title: album.title,
                subtitle: album.artist,
                cover_url: album.cover_url,
                added_at: now(),
            });
            change(|shelf| {
                shelf.albums.retain(|album| album.uri != uri);
                shelf.albums.splice(0..0, new);
                Ok(())
            })
        }
        Some(Kind::Playlist) if is_own(uri) && !saved => change(|shelf| {
            shelf.lists.retain(|list| list.uri != uri);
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

// Moving to Spotify.

/// Copies what is in the account at YouTube Music. Blocks.
pub fn take_from_account() -> Result<()> {
    let mut albums = Vec::new();
    let mut liked = Vec::new();
    let mut lists = Vec::new();
    for entry in youtube::library()? {
        if entry.kind == Kind::Album {
            albums.push(entry);
            continue;
        }
        let (_, songs) = youtube::whole_list(&entry.uri)?;
        let songs = songs.into_iter();
        let songs = songs.map(|(job, details)| to_song(&job.uri.to_uri(), details));
        let songs: Vec<Song> = songs.collect();
        match entry.uri.ends_with(":VLLM") {
            true => liked = songs,
            false if songs.is_empty() => {}
            false => lists.push((entry.title, songs)),
        }
    }
    change(|shelf| {
        albums.retain(|new| !shelf.albums.iter().any(|old| old.uri == new.uri));
        liked.retain(|new| !shelf.liked.iter().any(|old| old.uri == new.uri));
        shelf.albums.append(&mut albums);
        shelf.liked.append(&mut liked);
        for (title, songs) in lists.into_iter().rev() {
            add_list(shelf, &title, songs);
        }
        Ok(())
    })
}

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
    while let Some(album) = read(|shelf| shelf.albums.last().cloned()) {
        let query = format!("{} {}", plain(&album.title), album.subtitle);
        let mut found = search(client, &query).await?.albums.into_iter();
        let there = found.find(|found| {
            let title = plain(&found.title) == plain(&album.title);
            title && same_artist(&found.subtitle, &album.subtitle)
        });
        if let Some(there) = &there {
            client.set_saved(&there.uri, true).await?;
        }
        change(|shelf| {
            shelf.albums.retain(|saved| saved.uri != album.uri);
            miss(shelf, &album.title, &album.subtitle, there.is_none());
            Ok(())
        })?;
    }
    while let Some(list) = read(|shelf| shelf.lists.last().cloned()) {
        move_list(client, list).await?;
    }
    change(|shelf| Ok(std::mem::take(&mut shelf.missing)))
}

fn miss(shelf: &mut Shelf, title: &str, artist: &str, missing: bool) {
    if missing {
        shelf.missing.push(format!("{artist} - {title}"));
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
    change(|shelf| {
        shelf.lists.retain(|moved| moved.uri != *uri);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str, title: &str) -> Song {
        Song {
            uri: format!("spotify:yt-track:{id}"),
            title: title.into(),
            artist: "Ida & Otto".into(),
            album: String::new(),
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
        set_saved("spotify:yt-track:c", false).unwrap();
        set_saved(&uri, false).unwrap();
        assert!(is_empty() && resolve(&uri).is_err());
    }
}
