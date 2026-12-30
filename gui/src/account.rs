//! What the user saved in their Spotify account, and what they played here.
//! Both are kept in files, so they are there at once and without a network.
//! UI thread only.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use spotiplayer_core::browse::{Entry, Kind, Library};
use spotiplayer_core::folders::{FolderEdit, Folders};
use spotiplayer_core::uri::LIKED_SONGS;

use crate::{platform, App, Controller};

const MAX_PLAYED: usize = 100;
const MAX_SEARCHES: usize = 12;
/// Episodes heard this far are over.
const HEARD: f32 = 0.97;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct History {
    /// Lists that were played, the latest first, with the time.
    played: Vec<(Entry, i64)>,
    positions: Places,
    searches: Vec<Entry>,
    /// When there was a look for new songs to download.
    checked: i64,
}

#[derive(Default)]
struct State {
    library: Library,
    history: History,
    /// Asked for since the start of the app.
    synced: bool,
    syncing: bool,
    /// Changes that Spotify does not know yet, and what there was before.
    folder_edits: VecDeque<FolderEdit>,
    folders_before: Folders,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn file(name: &str) -> PathBuf {
    platform::settings_path().with_file_name(name)
}

pub fn load<T: DeserializeOwned + Default>(name: &str) -> T {
    let bytes = std::fs::read(file(name)).ok();
    bytes
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save(name: &str, value: &impl Serialize) {
    crate::cloud::changed(name);
    let write = || -> std::io::Result<()> {
        let new = file(name).with_extension("new");
        std::fs::write(&new, serde_json::to_vec(value)?)?;
        std::fs::rename(new, file(name))
    };
    if let Err(e) = write() {
        log::warn!("cannot save {name}: {e}");
    }
}

fn save_library() {
    STATE.with_borrow(|state| save("account.json", &state.library));
}

fn save_history() {
    STATE.with_borrow(|state| save("history.json", &state.history));
}

pub fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs() as i64)
}

pub fn restore() {
    let state = State {
        library: load("account.json"),
        history: load("history.json"),
        ..Default::default()
    };
    STATE.set(state);
}

/// After signing out, as someone else may sign in.
pub fn forget() {
    STATE.with_borrow_mut(|state| {
        state.library = Library::default();
        state.synced = false;
    });
    save_library();
    crate::marks::forget();
}

pub fn read<T>(read: impl FnOnce(&Library) -> T) -> T {
    STATE.with_borrow(|state| read(&state.library))
}

pub fn is_syncing() -> bool {
    STATE.with_borrow(|state| state.syncing)
}

pub fn is_saved(uri: &str) -> bool {
    read(|library| {
        uri == LIKED_SONGS
            || library.liked.contains(uri)
            || library.entries.iter().any(|entry| entry.uri == uri)
    })
}

/// Playlists the user can add songs to.
pub fn own_playlists() -> Vec<Entry> {
    read(|library| {
        let own = |entry: &&Entry| {
            entry.kind == Kind::Playlist
                && !library.name.is_empty()
                && entry.subtitle == library.name
        };
        library.entries.iter().filter(own).cloned().collect()
    })
}

/// Asks Spotify for the library once after the start, or when the user wants
/// to. Never on its own after that.
pub fn sync(c: &Rc<Controller>, app: &App, wanted: bool) {
    let known = STATE.with_borrow_mut(|state| {
        if state.syncing || (state.synced && !wanted) {
            return None;
        }
        (state.synced, state.syncing) = (true, true);
        Some(state.library.clone())
    });
    let Some(known) = known else { return };
    crate::pages::library_changed(app);
    crate::marks::sync(c);
    c.worker.ask(
        move |source| async move { source.library(&known).await },
        move |app, answer| {
            STATE.with_borrow_mut(|state| state.syncing = false);
            match answer {
                Ok(mut library) => {
                    STATE.with_borrow_mut(|state| {
                        // It may not know the latest changes.
                        if !state.folder_edits.is_empty() {
                            library.folders = state.library.folders.clone();
                        }
                        state.library = library;
                    });
                    save_library();
                }
                // What was there before is still shown.
                Err(e) if wanted => app.set_message(e.into()),
                Err(_) => {}
            }
            crate::pages::library_changed(app);
        },
    );
}

/// Shows the change at once and takes it back if Spotify refuses.
pub fn set_saved(c: &Rc<Controller>, app: &App, entry: &Entry, saved: bool) {
    change(entry, saved);
    crate::pages::library_changed(app);
    app.set_notice(
        match (entry.kind, saved) {
            (Kind::Track, true) => "Added to Liked Songs",
            (Kind::Track, false) => "Removed from Liked Songs",
            (Kind::Artist | Kind::Podcast, true) => "Following",
            (Kind::Artist | Kind::Podcast, false) => "Not following any more",
            (_, true) => "Added to Your Library",
            (_, false) => "Removed from Your Library",
        }
        .into(),
    );
    let (uri, entry) = (entry.uri.clone(), entry.clone());
    c.worker.ask(
        move |source| async move { source.set_saved(&uri, saved).await },
        move |app, answer| {
            if let Err(e) = answer {
                change(&entry, !saved);
                app.set_notice(Default::default());
                app.set_message(e.into());
                crate::pages::library_changed(app);
            }
            save_library();
        },
    );
}

fn change(entry: &Entry, saved: bool) {
    STATE.with_borrow_mut(|state| {
        let library = &mut state.library;
        if entry.kind == Kind::Track {
            if saved {
                library.liked.insert(entry.uri.clone());
            } else {
                library.liked.remove(&entry.uri);
            }
            return;
        }
        library.entries.retain(|known| known.uri != entry.uri);
        if saved {
            let added_at = now();
            library.entries.insert(
                0,
                Entry {
                    added_at,
                    ..entry.clone()
                },
            );
        }
    });
}

pub fn folders() -> Folders {
    read(|library| library.folders.clone())
}

/// Shows the change at once and takes it back if Spotify refuses.
pub fn edit_folders(c: &Rc<Controller>, app: &App, edit: FolderEdit) {
    let first = STATE.with_borrow_mut(|state| {
        let first = state.folder_edits.is_empty();
        if first {
            state.folders_before = state.library.folders.clone();
        }
        state.library.folders.apply(&edit);
        state.folder_edits.push_back(edit);
        first
    });
    save_library();
    crate::pages::library_changed(app);
    if first {
        send_folders(c);
    }
}

/// One after the other, as each change builds on the list before it.
fn send_folders(c: &Rc<Controller>) {
    let next = STATE.with_borrow(|state| state.folder_edits.front().cloned());
    let Some(edit) = next else { return };
    c.worker.ask(
        move |source| async move { source.edit_folders(&edit).await },
        move |app, answer| {
            let problem = answer.err();
            STATE.with_borrow_mut(|state| {
                if problem.is_some() {
                    state.folder_edits.clear();
                    state.library.folders = state.folders_before.clone();
                } else if let Some(done) = state.folder_edits.pop_front() {
                    state.folders_before.apply(&done);
                }
            });
            match problem {
                Some(e) => {
                    save_library();
                    app.set_notice(Default::default());
                    app.set_message(e.into());
                    crate::pages::library_changed(app);
                }
                None => crate::playback::with_controller(send_folders),
            }
        },
    );
}

/// A playlist was created here or has a new name.
pub fn set_cover(uri: &str, url: &str) {
    STATE.with_borrow_mut(|state| {
        let mut entries = state.library.entries.iter_mut();
        if let Some(entry) = entries.find(|entry| entry.uri == uri) {
            entry.cover_url = Some(url.into());
        }
    });
    save_library();
}

pub fn put_playlist(uri: &str, title: &str) {
    STATE.with_borrow_mut(|state| {
        let library = &mut state.library;
        match library.entries.iter_mut().find(|entry| entry.uri == uri) {
            Some(entry) => entry.title = title.into(),
            None => library.entries.insert(
                0,
                Entry {
                    uri: uri.into(),
                    kind: Kind::Playlist,
                    title: title.into(),
                    subtitle: library.name.clone(),
                    cover_url: None,
                    added_at: now(),
                },
            ),
        }
    });
    save_library();
}

/// Drops what was played from YouTube Music, which only works without Spotify.
pub fn forget_youtube() {
    let of_youtube = |entry: &Entry| spotiplayer_core::youtube::is(&entry.uri);
    STATE.with_borrow_mut(|state| {
        let history = &mut state.history;
        history.played.retain(|(entry, _)| !of_youtube(entry));
        history.searches.retain(|entry| !of_youtube(entry));
    });
    save_history();
}

/// Remembers a list that is played now.
pub fn played(entry: Entry) {
    STATE.with_borrow_mut(|state| {
        let played = &mut state.history.played;
        played.retain(|(old, _)| old.uri != entry.uri);
        played.insert(0, (entry, now()));
        played.truncate(MAX_PLAYED);
    });
    save_history();
    crate::car::publish();
}

pub fn recent() -> Vec<(Entry, i64)> {
    STATE.with_borrow(|state| state.history.played.clone())
}

/// Where the user is in episodes, and how long these are.
pub type Places = HashMap<String, (u32, u32)>;

/// What was played, and the places in it.
pub fn places() -> (Vec<(Entry, i64)>, Places) {
    STATE.with_borrow(|state| {
        let history = &state.history;
        (history.played.clone(), history.positions.clone())
    })
}

/// Takes over what the account says.
pub fn replace_heard(mut played: Vec<(Entry, i64)>, positions: Places, searches: Vec<Entry>) {
    played.sort_by_key(|(_, at)| -at);
    played.truncate(MAX_PLAYED);
    STATE.with_borrow_mut(|state| {
        state.history.played = played;
        state.history.positions = positions;
        state.history.searches = searches;
    });
    save_history();
    crate::car::publish();
}

pub fn set_position(uri: &str, position_ms: u32, duration_ms: u32) {
    STATE.with_borrow_mut(|state| {
        let place = (position_ms, duration_ms);
        state.history.positions.insert(uri.into(), place);
    });
    save_history();
}

/// Where to go on with an episode.
pub fn position(uri: &str) -> u32 {
    match heard(uri) {
        part if part > HEARD => 0,
        _ => STATE.with_borrow(|state| {
            let place = state.history.positions.get(uri);
            place.map_or(0, |(position, _)| *position)
        }),
    }
}

/// How much of an episode the user has heard, from 0 to 1.
pub fn heard(uri: &str) -> f32 {
    STATE.with_borrow(|state| match state.history.positions.get(uri) {
        Some((position, duration)) if *duration > 0 => *position as f32 / *duration as f32,
        _ => 0.0,
    })
}

/// Whether it is `pause` seconds since this last said yes.
pub fn is_due(pause: i64) -> bool {
    let now = now();
    let due = STATE.with_borrow_mut(|state| {
        let due = (now - state.history.checked).abs() >= pause;
        if due {
            state.history.checked = now;
        }
        due
    });
    if due {
        save_history();
    }
    due
}

pub fn searched(entry: Entry) {
    STATE.with_borrow_mut(|state| {
        let searches = &mut state.history.searches;
        searches.retain(|old| old.uri != entry.uri);
        searches.insert(0, entry);
        searches.truncate(MAX_SEARCHES);
    });
    save_history();
}

pub fn searches() -> Vec<Entry> {
    STATE.with_borrow(|state| state.history.searches.clone())
}

pub fn forget_searches() {
    STATE.with_borrow_mut(|state| state.history.searches.clear());
    save_history();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(uri: &str, kind: Kind) -> Entry {
        Entry {
            uri: uri.into(),
            kind,
            title: uri.into(),
            ..Default::default()
        }
    }

    #[test]
    fn saves_and_removes() {
        let (song, album) = (entry("t", Kind::Track), entry("a", Kind::Album));
        change(&song, true);
        change(&album, true);
        change(&album, true);
        assert!(is_saved("t") && is_saved("a") && is_saved(LIKED_SONGS));
        assert_eq!(read(|library| library.entries.len()), 1);
        change(&song, false);
        change(&album, false);
        assert!(!is_saved("t") && !is_saved("a"));
    }

    #[test]
    fn goes_on_with_episodes() {
        STATE.with_borrow_mut(|state| {
            let positions = &mut state.history.positions;
            positions.insert("half".into(), (500, 1000));
            positions.insert("over".into(), (990, 1000));
        });
        assert_eq!((position("half"), heard("half")), (500, 0.5));
        assert_eq!((position("over"), position("new")), (0, 0));
    }
}
