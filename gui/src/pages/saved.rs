//! Your Library: what is saved in the account or was downloaded.

use std::collections::HashMap;

use slint::{ComponentHandle, SharedString, Timer};
use spotiplayer_core::browse::{Entry, Kind};
use spotiplayer_core::folders::{Folder, Folders};
use spotiplayer_core::uri::LIKED_SONGS;

use super::artist::show_followed;
use super::home::show_home;
use super::{
    client, kept_by_uri, kind_of, library_shows, long_note, show_open, to_row, with, PAGES,
    REFRESH_DELAY,
};
use crate::covers::Row;
use crate::{account, library, marks, playback, App, Page, Wishes};

// Your Library.

pub(super) fn entry_of(collection: &crate::Collection, added_at: i64) -> Entry {
    Entry {
        uri: collection.uri.to_string(),
        kind: kind_of(collection),
        title: collection.title.to_string(),
        subtitle: collection.artist.to_string(),
        cover_url: library::cover_url(collection.id),
        added_at,
    }
}

/// How the list is sorted.
fn sort(rows: &mut [Row], order: i32, played: &HashMap<String, i64>) {
    let time = |row: &Row| {
        let played = played.get(&row.entry.uri).copied().unwrap_or(0);
        played.max(row.entry.added_at)
    };
    match order {
        1 => rows.sort_by_key(|row| std::cmp::Reverse(row.entry.added_at)),
        2 => rows.sort_by_cached_key(|row| row.entry.title.to_lowercase()),
        3 => rows.sort_by_cached_key(|row| {
            let by = row.entry.subtitle.to_lowercase();
            (by.is_empty(), by, row.entry.title.to_lowercase())
        }),
        _ => rows.sort_by_key(|row| std::cmp::Reverse(time(row))),
    }
}

pub(super) fn show_library(app: &App) {
    crate::car::publish();
    let client = client(app);
    client.set_syncing(account::is_syncing());
    let (filter, query) = (client.get_filter(), client.get_library_query());
    let query = query.trim().to_lowercase();
    let (folders, folder) = (account::folders(), client.get_folder());
    let folder = folders.get(&folder);
    client.set_folder_name(folder.map_or("", |folder| &folder.name).into());
    let kept = library::kept();
    let by_uri = kept_by_uri();
    let mut all: Vec<Row> = Vec::new();
    for (collection, added) in &kept {
        if collection.uri == LIKED_SONGS {
            continue;
        }
        let entry = entry_of(collection, *added);
        let mut row = to_row(entry, long_note, &by_uri);
        // Those that failed or are still loading have no address.
        row.id = collection.id;
        if collection.busy || collection.failed || collection.loading {
            row.note = match collection.failed || collection.loading {
                true => collection.info.to_string(),
                false => collection.status.to_string(),
            };
        }
        all.push(row);
    }
    let rest = account::read(|library| library.entries.clone());
    let rest = rest
        .into_iter()
        .filter(|entry| !by_uri.contains_key(entry.uri.as_str()));
    all.extend(rest.map(|entry| to_row(entry, long_note, &by_uri)));

    let podcasts = !app.global::<Wishes>().get_hide_podcasts();
    let fits = |row: &Row| {
        if !podcasts && row.entry.kind == Kind::Podcast {
            return false;
        }
        let kind = match filter.as_str() {
            "" => true,
            "Downloaded" => kept.iter().any(|(c, _)| c.id == row.id && c.saved),
            kind => row.entry.kind.name() == kind,
        };
        let found = || {
            row.entry.title.to_lowercase().contains(&query)
                || row.entry.subtitle.to_lowercase().contains(&query)
                || (row.id > 0 && library::matches(row.id, &query))
        };
        kind && (query.is_empty() || found())
    };
    // Searching looks into all folders.
    let folded = query.is_empty() && matches!(filter.as_str(), "" | "Playlist");
    all.retain(|row| {
        let place = folders.folder_of(&row.entry.uri);
        match folder {
            Some(folder) => place == Some(&folder.uri) && (!folded || fits(row)),
            None => (!folded || place.is_none()) && fits(row),
        }
    });
    let played: HashMap<String, i64> = account::recent()
        .into_iter()
        .map(|(entry, time)| (entry.uri, time))
        .collect();
    sort(&mut all, client.get_sort(), &played);
    let pinned = marks::pinned();
    let place = |row: &Row| pinned.iter().position(|uri| *uri == row.entry.uri);

    if folded || folder.is_some() {
        let own = folder.map(|folder| folder.uri.as_str());
        let shown = folders.all.iter();
        let shown = shown.filter(|folder| folders.folder_of(&folder.uri) == own);
        let mut shown: Vec<Row> = shown.map(|folder| folder_row(&folders, folder)).collect();
        shown.append(&mut all);
        all = shown;
    }
    // What is not pinned stays in its order.
    all.sort_by_key(|row| place(row).unwrap_or(usize::MAX));
    let liked = liked_row(&by_uri);
    if folder.is_none()
        && (app.get_signed_in() || app.global::<crate::YouTube>().get_alone() || liked.id > 0)
        && fits(&liked)
    {
        let above = |row: &&Row| place(row) < place(&liked);
        let above = match place(&liked) {
            Some(_) => all.iter().take_while(above).count(),
            None => all.iter().take_while(|row| place(row).is_some()).count(),
        };
        all.insert(above, liked);
    }
    with(|pages| pages.library.set(all));
}

fn folder_row(folders: &Folders, folder: &Folder) -> Row {
    let lists = folders.inside.values();
    let count = lists.filter(|parent| **parent == folder.uri).count();
    Row {
        note: match count {
            1 => "Folder • 1 playlist".into(),
            count => format!("Folder • {count} playlists"),
        },
        entry: Entry {
            uri: folder.uri.clone(),
            kind: Kind::Folder,
            title: folder.name.clone(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn liked_row(kept: &HashMap<SharedString, crate::Collection>) -> Row {
    let count = account::read(|library| library.liked.len());
    let entry = Entry {
        uri: LIKED_SONGS.into(),
        kind: Kind::Playlist,
        title: "Liked Songs".into(),
        ..Default::default()
    };
    let mut row = to_row(entry, long_note, kept);
    if count > 0 {
        let songs = if count == 1 { "song" } else { "songs" };
        row.note = format!("Playlist • {count} {songs}");
    }
    row
}

/// Something in the library changed. Shown a little later, as there may be
/// more to come.
/// Who is signed in, as their friends know them.
pub(super) fn show_name(app: &App) {
    let name = match app.get_signed_in() {
        true => account::read(|library| library.name.clone()),
        false => String::new(),
    };
    let initial = name.chars().next().map(|first| first.to_uppercase());
    let client = client(app);
    client.set_initial(initial.map_or_else(String::new, |i| i.to_string()).into());
    client.set_name(name.into());
}

pub fn library_changed(app: &App) {
    let first = PAGES.with_borrow_mut(|pages| {
        let Some(pages) = pages else { return false };
        !std::mem::replace(&mut pages.refreshing, true)
    });
    if !first {
        return;
    }
    let weak = app.as_weak();
    Timer::single_shot(REFRESH_DELAY, move || {
        with(|pages| pages.refreshing = false);
        let Some(app) = weak.upgrade() else { return };
        client(&app).set_syncing(account::is_syncing());
        show_name(&app);
        show_open(&app, app.get_open().id);
        playback::show_liked(&app);
        if library_shows(&app) {
            show_library(&app);
        }
        match app.get_page() {
            Page::Home => show_home(&app),
            Page::Artist => show_followed(&app),
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(title: &str, by: &str, added_at: i64) -> Row {
        Row {
            entry: Entry {
                uri: title.into(),
                title: title.into(),
                subtitle: by.into(),
                added_at,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn sorts_the_library() {
        let played = HashMap::from([("b".to_string(), 50)]);
        let sorted = |order| {
            let mut rows = vec![row("a", "", 10), row("C", "Zoe", 30), row("b", "ann", 20)];
            sort(&mut rows, order, &played);
            let titles: Vec<String> = rows.into_iter().map(|row| row.entry.title).collect();
            titles.concat()
        };
        assert_eq!(sorted(0), "bCa");
        assert_eq!(sorted(1), "Cba");
        assert_eq!(sorted(2), "abC");
        assert_eq!(sorted(3), "bCa");
    }
}
