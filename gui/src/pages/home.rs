//! The page with what was played and what Spotify suggests.

use std::rc::Rc;
use std::time::Duration;

use slint::ComponentHandle;
use spotiplayer_core::browse::{Entry, Kind, NewEpisode};

use super::artist::DAY;
use super::saved::entry_of;
use super::{client, rows, short_note, show_shelves, with};
use crate::covers::Row;
use crate::{account, library, App, Controller, Wishes};

const TILES: usize = 8;

const PER_SHELF: usize = 20;

/// The names of the lists made here, so that they are not mistaken for others.
pub(super) const TOP: &str = ":top";

// Home.

pub(super) fn show_home(app: &App) {
    let client = client(app);
    let podcasts = !app.global::<Wishes>().get_hide_podcasts();
    let filter = if podcasts {
        client.get_home_filter()
    } else {
        1
    };
    let recent: Vec<Entry> = account::recent()
        .into_iter()
        .map(|(entry, _)| entry)
        .filter(|entry| podcasts || entry.kind != Kind::Podcast)
        .collect();
    let saved: Vec<Entry> = account::read(|library| library.entries.clone());
    let own: Vec<Entry> = library::kept()
        .into_iter()
        .filter(|(collection, _)| !collection.failed && !collection.uri.is_empty())
        .map(|(collection, added)| entry_of(&collection, added))
        .collect();

    let mut tiles: Vec<Entry> = Vec::new();
    let mut fill = |entries: &[Entry]| {
        for entry in entries {
            let fits = filter != 1 || entry.kind != Kind::Podcast;
            if tiles.len() < TILES && fits && !tiles.iter().any(|tile| tile.uri == entry.uri) {
                tiles.push(entry.clone());
            }
        }
    };
    fill(&recent);
    fill(&own);
    fill(&saved);

    let of = |kind: Kind| -> Vec<Entry> {
        let mut found: Vec<Entry> = Vec::new();
        for entry in saved.iter().chain(&own) {
            if entry.kind == kind && !found.iter().any(|known| known.uri == entry.uri) {
                found.push(entry.clone());
            }
        }
        found.sort_by_key(|entry| std::cmp::Reverse(entry.added_at));
        found.truncate(PER_SHELF);
        found
    };
    let mut shelves: Vec<(String, &'static str, Vec<Row>)> = Vec::new();
    let mut add = |title: &str, entries: Vec<Entry>| {
        if !entries.is_empty() {
            shelves.push((title.to_string(), "cards", rows(entries, short_note)));
        }
    };
    if filter != 2 {
        let by_spotify = |entry: &Entry| entry.subtitle == "Spotify";
        let (made, lists): (Vec<_>, Vec<_>) = of(Kind::Playlist).into_iter().partition(by_spotify);
        if recent.len() > 2 {
            let music = recent.iter().filter(|entry| entry.kind != Kind::Podcast);
            add("Jump back in", music.take(PER_SHELF).cloned().collect());
        }
        add("Made for you", made);
        add("Your playlists", lists);
        add("Albums you saved", of(Kind::Album));
        if let Some((name, artists)) = with(|pages| pages.similar.clone()) {
            add(&format!("More like {name}"), artists);
        }
        add("Your artists", of(Kind::Artist));
    }
    if filter != 1 {
        add("Your audiobooks", of(Kind::Audiobook));
        add("Your shows", of(Kind::Podcast));
        let episodes = with(|pages| pages.episodes.clone());
        let episodes: Vec<Row> = episodes.iter().map(episode_row).collect();
        if !episodes.is_empty() {
            let place = if filter == 2 { 0 } else { shelves.len().min(1) };
            shelves.insert(place, ("New episodes".into(), "episodes", episodes));
        }
    }
    let dramas = crate::drama::begun();
    if !dramas.is_empty() && filter != 2 {
        shelves.insert(0, ("Continue listening".into(), "episodes", dramas));
    }
    let changed = with(|pages| {
        pages.tiles.set(rows(tiles, short_note));
        show_shelves(&mut pages.shelves, shelves)
    });
    if let Some(shelves) = changed {
        client.set_shelves(shelves);
    }
}

/// Podcasts are hidden, or shown again.
pub fn podcasts_changed(app: &App) {
    if client(app).get_filter() == "Podcast" {
        client(app).set_filter(Default::default());
    }
    client(app).set_home_filter(0);
    // The next look at Home gets their episodes.
    with(|pages| pages.asked = false);
}

fn episode_row(episode: &NewEpisode) -> Row {
    let details = &episode.details;
    let uri = episode.job.uri.to_uri();
    let heard = account::heard(&uri);
    Row {
        note: format!(
            "{} • {}",
            library::date_text(details.date),
            crate::worker::duration(details.duration_ms)
        ),
        progress: heard,
        entry: Entry {
            uri,
            kind: Kind::Episode,
            title: details.known.title.clone(),
            subtitle: details.known.artist.clone(),
            cover_url: details.cover_url.clone(),
            added_at: details.date,
        },
        ..Default::default()
    }
}

/// Gets what Home shows besides the library, once.
pub(super) fn load_home(c: &Rc<Controller>, app: &App) {
    if !app.get_signed_in() || with(|pages| pages.asked) {
        return;
    }
    let podcasts = !app.global::<Wishes>().get_hide_podcasts();
    let shows: Vec<String> = account::read(|library| {
        let shows = library.entries.iter();
        let shows = shows.filter(|e| podcasts && e.kind == Kind::Podcast);
        shows.map(|show| show.uri.clone()).collect()
    });
    let artist = account::recent()
        .into_iter()
        .map(|(entry, _)| entry)
        .chain(account::read(|library| library.entries.clone()))
        .find(|entry| entry.kind == Kind::Artist);
    if shows.is_empty() && artist.is_none() {
        return;
    }
    with(|pages| pages.asked = true);
    if !shows.is_empty() {
        c.worker.ask_kept(
            format!("episodes {}", shows.join(" ")),
            Duration::from_secs(60 * 60),
            move |source| async move { source.new_episodes(&shows).await },
            |app, answer| {
                if let Ok(episodes) = answer {
                    with(|pages| pages.episodes = episodes);
                    show_home(app);
                }
            },
        );
    }
    if let Some(artist) = artist {
        c.worker.ask_kept(
            format!("artist {}", artist.uri),
            DAY,
            move |source| async move { source.artist(&artist.uri).await },
            |app, answer| {
                if let Ok(page) = answer {
                    with(|pages| pages.similar = Some((page.name, page.related)));
                    show_home(app);
                }
            },
        );
    }
}
