//! Folders of playlists. Spotify keeps them in the list of all playlists, as
//! an entry where a folder begins and another one where it ends.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use librespot_protocol::playlist4_external::{Item, Op};
use serde::{Deserialize, Serialize};

use crate::browse::{add_op, item, remove_op};
use crate::{Error, Result};

const PREFIX: &str = "spotify:folder:";
const START: &str = "spotify:start-group:";
const END: &str = "spotify:end-group:";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    /// "spotify:folder:" and the number Spotify gave it.
    pub uri: String,
    pub name: String,
}

/// The folders of an account and what is in them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Folders {
    pub all: Vec<Folder>,
    /// The folder of each playlist or folder that is in one.
    pub inside: HashMap<String, String>,
}

/// One change to the folders, which are given by their address.
#[derive(Clone, Debug, PartialEq)]
pub enum FolderEdit {
    /// A new one, already with this playlist in it.
    Create {
        folder: Folder,
        with: Option<String>,
    },
    Rename(Folder),
    /// What is in it stays in the library.
    Delete(String),
    /// Puts a playlist into a folder, or out of all of them.
    Put {
        playlist: String,
        folder: Option<String>,
    },
}

pub fn is_folder(uri: &str) -> bool {
    uri.starts_with(PREFIX)
}

impl Folder {
    pub fn new(name: &str) -> Self {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let number = since.map_or(0, |since| since.as_nanos() as u64);
        // Spread over all digits, like the ones of Spotify.
        let number = number.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        Self {
            uri: format!("{PREFIX}{number:016x}"),
            name: name.to_string(),
        }
    }

    fn start(&self) -> Item {
        let name = urlencoding::encode(&self.name).replace("%20", "+");
        item(&format!("{START}{}:{name}", number(&self.uri)))
    }

    fn end(&self) -> Item {
        item(&format!("{END}{}", number(&self.uri)))
    }
}

fn number(uri: &str) -> &str {
    uri.strip_prefix(PREFIX).unwrap_or(uri)
}

/// The folder that begins with this entry.
fn begins(uri: &str) -> Option<Folder> {
    let (number, name) = uri.strip_prefix(START)?.split_once(':')?;
    let name = name.replace('+', " ");
    Some(Folder {
        uri: format!("{PREFIX}{number}"),
        name: match urlencoding::decode(&name) {
            Ok(name) => name.into_owned(),
            Err(_) => name,
        },
    })
}

impl Folders {
    /// Reads the entries of all playlists in their order.
    pub fn read<'a>(uris: impl IntoIterator<Item = &'a str>) -> Self {
        let mut folders = Self::default();
        let mut open: Vec<String> = Vec::new();
        for uri in uris {
            if let Some(number) = uri.strip_prefix(END) {
                // Also closes those whose end is missing.
                let begun = open.iter().rposition(|open| self::number(open) == number);
                if let Some(begun) = begun {
                    open.truncate(begun);
                }
                continue;
            }
            let folder = begins(uri);
            let own = folder.as_ref().map_or(uri, |folder| &folder.uri);
            if let Some(parent) = open.last() {
                folders.inside.insert(own.to_string(), parent.clone());
            }
            if let Some(folder) = folder {
                open.push(folder.uri.clone());
                folders.all.push(folder);
            }
        }
        folders
    }

    pub fn get(&self, uri: &str) -> Option<&Folder> {
        self.all.iter().find(|folder| folder.uri == uri)
    }

    pub fn folder_of(&self, uri: &str) -> Option<&str> {
        self.inside.get(uri).map(String::as_str)
    }

    /// Does what Spotify will do, to show it at once.
    pub fn apply(&mut self, edit: &FolderEdit) {
        match edit {
            FolderEdit::Create { folder, with } => {
                self.all.insert(0, folder.clone());
                if let Some(playlist) = with {
                    self.inside.insert(playlist.clone(), folder.uri.clone());
                }
            }
            FolderEdit::Rename(new) => {
                if let Some(folder) = self.all.iter_mut().find(|folder| folder.uri == new.uri) {
                    folder.name.clone_from(&new.name);
                }
            }
            FolderEdit::Delete(uri) => {
                self.all.retain(|folder| folder.uri != *uri);
                let parent = self.inside.remove(uri);
                let inside = std::mem::take(&mut self.inside).into_iter();
                self.inside = inside
                    .filter_map(|(list, folder)| {
                        if folder == *uri {
                            Some((list, parent.clone()?))
                        } else {
                            Some((list, folder))
                        }
                    })
                    .collect();
            }
            FolderEdit::Put { playlist, folder } => match folder {
                Some(folder) => drop(self.inside.insert(playlist.clone(), folder.clone())),
                None => drop(self.inside.remove(playlist)),
            },
        }
    }
}

/// What Spotify has to do for `edit` with a list of playlists that holds
/// `items` now.
pub(crate) fn ops(items: &[Item], edit: &FolderEdit) -> Result<Vec<Op>> {
    let start = |uri: &str| {
        let start = format!("{START}{}:", number(uri));
        items.iter().position(|item| item.uri().starts_with(&start))
    };
    let gone = || Error::Other("This folder does not exist any more".into());
    let list = |uri: &str| {
        let place = items.iter().position(|item| item.uri() == uri);
        // Lists of the user that were found elsewhere are not in there yet.
        place.map_or_else(
            || (None, item(uri)),
            |place| (Some(place), items[place].clone()),
        )
    };
    let take =
        |place: Option<usize>, item: &Item| place.map(|place| remove_op(place, item.clone()));
    Ok(match edit {
        FolderEdit::Create { folder, with } => {
            let mut new = vec![folder.start(), folder.end()];
            let mut ops = Vec::new();
            if let Some(uri) = with {
                let (place, item) = list(uri);
                ops.extend(take(place, &item));
                new.insert(1, item);
            }
            ops.push(add_op(Some(0), new));
            ops
        }
        FolderEdit::Rename(folder) => {
            let place = start(&folder.uri).ok_or_else(gone)?;
            vec![
                remove_op(place, items[place].clone()),
                add_op(Some(place), vec![folder.start()]),
            ]
        }
        FolderEdit::Delete(uri) => {
            let begin = start(uri).ok_or_else(gone)?;
            let end = format!("{END}{}", number(uri));
            let end = items.iter().position(|item| item.uri() == end);
            // From the back, so that the places stay right.
            let mut places: Vec<usize> = end.into_iter().chain([begin]).collect();
            places.sort_unstable_by_key(|place| std::cmp::Reverse(*place));
            let places = places.into_iter();
            places
                .map(|place| remove_op(place, items[place].clone()))
                .collect()
        }
        FolderEdit::Put { playlist, folder } => {
            let (place, item) = list(playlist);
            let to = match folder {
                Some(folder) => {
                    let begin = start(folder).ok_or_else(gone)?;
                    // It moves up when the playlist is taken out before it.
                    begin + 1 - usize::from(place.is_some_and(|place| place < begin))
                }
                None => 0,
            };
            let mut ops: Vec<Op> = take(place, &item).into_iter().collect();
            ops.push(add_op(Some(to), vec![item]));
            ops
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browse::tests::apply;

    const LIST: [&str; 7] = [
        "a",
        "spotify:start-group:1:At+home%21",
        "b",
        "spotify:start-group:2:Deep",
        "c",
        "spotify:end-group:2",
        "spotify:end-group:1",
    ];

    fn folder(number: u32, name: &str) -> Folder {
        Folder {
            uri: format!("{PREFIX}{number}"),
            name: name.into(),
        }
    }

    #[test]
    fn reads_folders_in_folders() {
        let folders = Folders::read(LIST);
        assert_eq!(folders.all, [folder(1, "At home!"), folder(2, "Deep")]);
        assert_eq!(folders.folder_of("a"), None);
        assert_eq!(folders.folder_of("b"), Some("spotify:folder:1"));
        assert_eq!(folders.folder_of("c"), Some("spotify:folder:2"));
        assert_eq!(
            folders.folder_of("spotify:folder:2"),
            Some("spotify:folder:1")
        );
        // Broken lists do not break anything.
        Folders::read(["spotify:end-group:9", "spotify:start-group:1", "x"]);
    }

    #[test]
    fn changes_here_and_at_spotify_are_the_same() {
        let one = || Some("spotify:folder:1".to_string());
        let put = |playlist: &str, folder| FolderEdit::Put {
            playlist: playlist.into(),
            folder,
        };
        let edits = [
            FolderEdit::Create {
                folder: folder(3, "New & old"),
                with: Some("c".into()),
            },
            FolderEdit::Create {
                folder: folder(3, "Empty"),
                with: None,
            },
            FolderEdit::Rename(folder(2, "Ümlaut + more")),
            FolderEdit::Delete("spotify:folder:2".into()),
            FolderEdit::Delete("spotify:folder:1".into()),
            put("a", one()),
            put("c", one()),
            put("b", Some("spotify:folder:2".into())),
            put("c", None),
            put("d", one()),
        ];
        let items: Vec<Item> = LIST.iter().map(|uri| item(uri)).collect();
        for edit in edits {
            let there = apply(items.clone(), &ops(&items, &edit).unwrap());
            let there = Folders::read(there.iter().map(String::as_str));
            let mut here = Folders::read(LIST);
            here.apply(&edit);
            assert_eq!(here, there, "{edit:?}");
        }
        assert!(ops(&items, &FolderEdit::Delete("spotify:folder:7".into())).is_err());
        assert!(is_folder(&Folder::new("x").uri));
    }
}
