//! The page to search on.

use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Model, ModelRc, TimerMode};
use spotiplayer_core::browse::{Entry, Found, Kind};
use spotiplayer_core::uri::is_spotify_link;
use spotiplayer_core::Job;

use super::saved::entry_of;
use super::{client, long_note, rows, with};
use crate::{account, library, App, Client, Controller};

/// While the user types.
const SEARCH_DELAY: Duration = Duration::from_millis(350);

pub(super) const MAX_FOUND: usize = 100;

pub const SEARCH: &str = "spotify:search";

// Search.

pub(super) fn show_searches() {
    let searches = rows(account::searches(), long_note);
    with(|pages| pages.searches.set(searches));
}

pub(super) fn search(c: &Rc<Controller>, app: &App, text: &str) {
    let text = text.trim().to_string();
    let client = client(app);
    if text.split_whitespace().any(is_spotify_link) {
        client.set_query(Default::default());
        c.add_links(app, &text);
        return;
    }
    let number = with(|pages| {
        pages.search += 1;
        pages.typing.stop();
        pages.search
    });
    client.set_search_note(Default::default());
    if text.is_empty() {
        client.set_searching(false);
        show_found(app, (0, 0), "", Found::default());
        return;
    }
    client.set_searching(true);
    // The own library is there at once.
    with(|pages| pages.hits = Found::default());
    show_hits(app);
    // Ids can only be given out here. Spotify sends no more than this.
    let ids = (c.new_id(), c.worker.reserve(MAX_FOUND));
    let worker = c.worker.handle();
    let ask = move || {
        let (asked, query) = (text.clone(), text.clone());
        worker.ask(
            move |source| async move { source.search(&asked).await },
            move |app, answer| {
                if with(|pages| pages.search) != number {
                    return;
                }
                let client = app.global::<Client>();
                client.set_searching(false);
                match answer {
                    Ok(found) => {
                        show_found(app, ids, &query, found);
                    }
                    Err(e) => client.set_search_note(e.into()),
                }
            },
        );
    };
    with(|pages| pages.typing.start(TimerMode::SingleShot, SEARCH_DELAY, ask));
}

/// `ids` are for the list with the tracks and for the first of them.
fn show_found(app: &App, ids: (i32, i32), query: &str, mut found: Found) {
    let playing = app.global::<crate::Playback>().get_context_uri();
    let old = with(|pages| std::mem::take(&mut pages.found_id));
    if library::find(old).is_some_and(|list| list.uri != playing) {
        library::remove(app, old);
    }
    let tracks = std::mem::take(&mut found.tracks);
    with(|pages| pages.hits = found);
    if tracks.is_empty() {
        client(app).set_found_tracks(ModelRc::default());
    } else {
        let (id, first) = ids;
        let (jobs, details): (Vec<(i32, Job)>, Vec<_>) = tracks
            .into_iter()
            .take(MAX_FOUND)
            .zip(first..)
            .map(|((job, details), track)| ((track, job), (track, details)))
            .unzip();
        library::visit(app, id, query);
        let uri = format!("{SEARCH}:{query}");
        library::fill(app, id, "Search", query, &uri, jobs);
        library::set_details(app, id, details);
        with(|pages| pages.found_id = id);
        client(app).set_found_tracks(library::model(id));
        library::set_visible(app, id, 0, MAX_FOUND);
    }
    show_hits(app);
}

const NOTHING: &str = "Nothing found";

/// The artists, albums and lists that fit what the user is looking for.
pub(super) fn show_hits(app: &App) {
    const FIRST: usize = 3;
    let client = client(app);
    let query = client.get_query().trim().to_lowercase();
    let hits = with(|pages| pages.hits.clone());
    let own = account::read(|library| library.entries.clone())
        .into_iter()
        .chain(
            library::kept()
                .into_iter()
                .map(|(collection, added)| entry_of(&collection, added)),
        )
        .filter(|entry| !query.is_empty() && entry.title.to_lowercase().contains(&query));
    let mut lists: Vec<Entry> = Vec::new();
    for entry in own {
        let list = matches!(entry.kind, Kind::Playlist | Kind::Podcast | Kind::Audiobook);
        if list && !entry.uri.is_empty() && !lists.iter().any(|known| known.uri == entry.uri) {
            lists.push(entry);
        }
    }
    let first = |entries: Vec<Entry>| entries.into_iter().take(FIRST);
    let entries: Vec<Entry> = match client.get_search_filter() {
        0 => first(hits.artists)
            .take(2)
            .chain(first(lists))
            .chain(first(hits.albums).take(2))
            .chain(first(hits.podcasts).take(1))
            .collect(),
        2 => hits.artists,
        3 => hits.albums,
        4 => lists,
        5 => hits.podcasts,
        _ => Vec::new(),
    };
    // Songs are only shown with some of the filters.
    let songs = matches!(client.get_search_filter(), 0 | 1 | 5);
    let none = entries.is_empty() && !(songs && client.get_found_tracks().row_count() > 0);
    let note = client.get_search_note();
    // Anything else is what went wrong.
    if note.is_empty() || note.starts_with(NOTHING) {
        let none = none && !query.is_empty() && !client.get_searching();
        let text = none.then(|| format!("{NOTHING} for \"{}\"", client.get_query().trim()));
        client.set_search_note(text.unwrap_or_default().into());
    }
    let entries = rows(entries, long_note);
    with(|pages| pages.found.set(entries));
}
