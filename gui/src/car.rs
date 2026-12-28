//! What a car shows, and what it asks for. The Android service reads the
//! lists from a file, so it can show them before the app itself runs.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use serde::Serialize;
use spotidownloader_core::browse::{Entry, Kind};
use spotidownloader_player::{Command, Context, Item};

use crate::{account, connect, covers, library, pages, platform, playback, App, Controller};

/// Nobody should scroll far while driving.
const MOST: usize = 100;
/// So long the queue in the car is.
const MOST_NEXT: usize = 30;

#[derive(Clone, Debug, PartialEq, Serialize)]
struct Section {
    title: &'static str,
    entries: Vec<Shown>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct Shown {
    uri: String,
    title: String,
    subtitle: String,
    /// The name of the file, if it is there.
    cover: Option<String>,
}

thread_local! {
    static LAST: RefCell<Vec<Section>> = RefCell::default();
}

/// Sorts what is there into the tabs of the car. `own` may hold things twice.
fn sections(
    recent: Vec<Entry>,
    own: Vec<Entry>,
    cover: impl Fn(&Entry) -> Option<String>,
) -> Vec<Section> {
    let mut seen = HashSet::new();
    let own: Vec<Entry> = own
        .into_iter()
        .filter(|entry| !entry.uri.is_empty() && seen.insert(entry.uri.clone()))
        .collect();
    let of = |entries: &[Entry], kinds: &[Kind]| {
        let fitting = entries.iter().filter(|entry| kinds.contains(&entry.kind));
        let shown = fitting.take(MOST).map(|entry| Shown {
            uri: entry.uri.clone(),
            title: entry.title.clone(),
            subtitle: entry.subtitle.clone(),
            cover: cover(entry),
        });
        shown.collect::<Vec<_>>()
    };
    let lists = [
        Kind::Playlist,
        Kind::Album,
        Kind::Artist,
        Kind::Podcast,
        Kind::Audiobook,
    ];
    // Cars show four tabs.
    let sections = [
        ("Recent", of(&recent, &lists)),
        ("Playlists", of(&own, &[Kind::Playlist])),
        ("Albums", of(&own, &[Kind::Album])),
        ("Artists", of(&own, &[Kind::Artist])),
    ];
    let sections = sections.into_iter();
    sections
        .filter(|(_, entries)| !entries.is_empty())
        .map(|(title, entries)| Section { title, entries })
        .collect()
}

fn own() -> Vec<Entry> {
    let mut own = account::read(|library| library.entries.clone());
    own.extend(pages::kept_entries());
    own
}

/// Call when something in the library is new.
pub fn publish() {
    if !cfg!(target_os = "android") {
        return;
    }
    let recent = account::recent();
    let recent = recent.into_iter().map(|(entry, _)| entry).collect();
    let sections = sections(recent, own(), |entry| {
        let url = entry.cover_url.as_ref()?;
        let sizes = [covers::CARD, covers::ROW].into_iter();
        let mut files = sizes.map(|size| crate::worker::cover_file(url, size));
        let file = files.find(|file| file.exists())?;
        Some(file.file_name()?.to_str()?.to_string())
    });
    LAST.with_borrow_mut(|last| {
        if *last != sections {
            account::save("car.json", &sections);
            *last = sections;
            platform::lists_changed();
        }
    });
}

/// The next songs, for the car to show.
pub fn queue(next: &[Item]) -> String {
    #[derive(Serialize)]
    struct Next<'a> {
        title: &'a str,
        artist: &'a str,
    }
    let next = next.iter().take(MOST_NEXT).map(|item| Next {
        title: &item.title,
        artist: &item.artist,
    });
    serde_json::to_string(&next.collect::<Vec<_>>()).unwrap_or_default()
}

/// What someone meant by saying `query`.
fn best(query: &str, own: Vec<Entry>) -> Option<Entry> {
    let query = query.trim().to_lowercase();
    let mut fitting: Vec<(usize, Entry)> = own
        .into_iter()
        .filter(|entry| !entry.uri.is_empty())
        .filter_map(|entry| {
            let title = entry.title.to_lowercase();
            // Whole names first, then the shortest.
            let fits = title == query || (query.chars().count() > 3 && title.contains(&query));
            fits.then(|| (title.len() - query.len(), entry))
        })
        .collect();
    fitting.sort_by_key(|(more, _)| *more);
    fitting.into_iter().next().map(|(_, entry)| entry)
}

/// Something is to play: an address, or what someone said after "search:".
/// Nothing at all goes on with what there was.
pub fn wanted(c: &Rc<Controller>, app: &App, what: &str) {
    let Some(query) = what.strip_prefix("search:") else {
        return match what {
            "" => playback::send(Command::Play),
            uri => pages::play_address(c, app, uri, ""),
        };
    };
    if query.trim().is_empty() {
        return playback::send(Command::Play);
    }
    if let Some(entry) = best(query, own()) {
        return pages::play_address(c, app, &entry.uri, &entry.title);
    }
    let (asked, query) = (query.to_string(), query.to_string());
    c.worker.ask(
        move |source| async move { source.search(&asked).await },
        move |app: &App, answer| {
            let found = match answer {
                Ok(found) => found.tracks,
                Err(e) => return app.set_message(e.into()),
            };
            let items: Vec<Item> = found
                .into_iter()
                .map(|(job, details)| {
                    let uri = job.uri.to_uri();
                    Item {
                        file: library::file(&uri),
                        ..connect::to_item(uri, Some(details))
                    }
                })
                .filter(|item| !item.title.is_empty())
                .collect();
            if items.is_empty() {
                app.set_notice(format!("Nothing found for \"{query}\"").into());
            }
            let context = Context {
                uri: format!("{}:{query}", pages::SEARCH),
                kind: "Search".into(),
                title: query,
            };
            playback::play(context, items, Some(0));
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(uri: &str, kind: Kind, title: &str) -> Entry {
        Entry {
            uri: uri.into(),
            kind,
            title: title.into(),
            ..Default::default()
        }
    }

    #[test]
    fn sorts_into_tabs() {
        let own = vec![
            entry("a", Kind::Playlist, "One"),
            entry("a", Kind::Playlist, "One"),
            entry("", Kind::Playlist, "Not there yet"),
            entry("b", Kind::Album, "Two"),
        ];
        let recent = vec![entry("t", Kind::Track, "Song"), own[3].clone()];
        let sections = sections(recent, own, |_| Some("x.jpg".into()));
        let titles: Vec<_> = sections
            .iter()
            .map(|s| (s.title, s.entries.len()))
            .collect();
        assert_eq!(titles, [("Recent", 1), ("Playlists", 1), ("Albums", 1)]);
        assert_eq!(sections[0].entries[0].uri, "b");
    }

    #[test]
    fn finds_what_was_said() {
        let own = || {
            vec![
                entry("long", Kind::Playlist, "Road trip 2024"),
                entry("short", Kind::Playlist, "Road Trip"),
                entry("other", Kind::Album, "Rain"),
            ]
        };
        let found = |query: &str| best(query, own()).map(|entry| entry.uri);
        assert_eq!(found(" road trip ").as_deref(), Some("short"));
        assert_eq!(found("trip 20").as_deref(), Some("long"));
        // Too short to mean a part of something.
        assert_eq!(found("ai"), None);
        assert_eq!(found("something else"), None);
    }

    #[test]
    fn tells_the_queue() {
        let item = Item {
            title: "A \"song\"".into(),
            artist: "B".into(),
            ..Default::default()
        };
        assert_eq!(queue(&[item]), r#"[{"title":"A \"song\"","artist":"B"}]"#);
        assert_eq!(queue(&[]), "[]");
    }
}
