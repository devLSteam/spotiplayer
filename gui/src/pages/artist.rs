//! The page of an artist.

use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Image, Model, ModelRc};
use spotiplayer_core::browse::{Entry, Kind};
use spotiplayer_core::Job;

use super::home::TOP;
use super::{client, rows, show_shelves, with};
use crate::{account, boards, covers, library, App, Client, Controller};

// Artists.

/// How long what an artist made is taken as known.
pub(super) const DAY: Duration = Duration::from_secs(24 * 60 * 60);

pub(super) fn load_artist(c: &Rc<Controller>, app: &App, uri: &str) {
    let client = client(app);
    let list = client.get_artist_list();
    let same = client.get_artist_uri() == uri && client.get_artist_note().is_empty();
    if same && library::find(list).is_some() {
        library::set_visible(app, list, 0, 16);
        show_followed(app);
        return;
    }
    let known = account::read(|library| {
        let mut entries = library.entries.iter();
        entries.find(|entry| entry.uri == uri).cloned()
    });
    client.set_artist_uri(uri.into());
    client.set_artist(known.map(|entry| entry.title).unwrap_or_default().into());
    client.set_artist_cover(Image::default());
    client.set_artist_tint(slint::Color::from_rgb_u8(0x33, 0x33, 0x33));
    client.set_artist_about(Default::default());
    client.set_artist_note(Default::default());
    client.set_artist_loading(true);
    client.set_artist_tracks(ModelRc::default());
    client.set_artist_shelves(ModelRc::default());
    client.set_artist_list(0);
    with(|pages| {
        pages.artist = None;
        pages.artist_shelves.clear();
    });
    show_followed(app);
    let id = c.new_id();
    // Popular songs are at most ten.
    let first = c.worker.reserve(32);
    let (asked, wanted) = (uri.to_string(), uri.to_string());
    let shared = c.worker.handle();
    c.worker.ask_kept(
        format!("artist {asked}"),
        DAY,
        move |source| async move { source.artist(&asked).await },
        move |app, answer| {
            let client = app.global::<Client>();
            if client.get_artist_uri() != wanted {
                return;
            }
            client.set_artist_loading(false);
            let page = match answer {
                Ok(page) => page,
                Err(e) => {
                    client.set_artist_note(e.into());
                    return;
                }
            };
            client.set_artist(page.name.as_str().into());
            client.set_artist_about(page.about.as_str().into());
            // The second time, something is new.
            let again = library::find(id).is_some();
            let first = if again { first + 16 } else { first };
            let jobs: Vec<(i32, Job)> = (first..).zip(page.popular.iter().cloned()).collect();
            if !again {
                library::visit(app, id, &page.name);
            }
            let list = format!("{wanted}{TOP}");
            library::fill(app, id, "Artist", &page.name, &list, jobs.clone());
            client.set_artist_list(id);
            client.set_artist_tracks(library::model(id));
            library::set_visible(app, id, 0, 16);
            shared.load_details(id, jobs);
            let shelves = [
                ("Albums", &page.albums),
                ("Singles and EPs", &page.singles),
                ("Fans also like", &page.related),
            ];
            // The titles of the shelves say what they are.
            let none = |_: &Entry| String::new();
            let shelves = shelves
                .into_iter()
                .filter(|(_, entries)| !entries.is_empty())
                .map(|(title, entries)| {
                    let rows = rows(entries.iter().cloned(), none);
                    (
                        title.to_string(),
                        "cards",
                        crate::drama::noted(rows, &page.name),
                    )
                })
                .collect();
            let shelves = with(|pages| show_shelves(&mut pages.artist_shelves, shelves));
            // They stay if only what is in them changed.
            if let Some(shelves) = shelves {
                for (index, mut shelf) in shelves.iter().enumerate() {
                    let singles = match shelf.title.as_str() {
                        "Albums" => false,
                        "Singles and EPs" => true,
                        _ => continue,
                    };
                    shelf.all = boards::releases_of(&wanted, singles).into();
                    shelves.set_row_data(index, shelf);
                }
                client.set_artist_shelves(shelves);
            }
            if let Some(url) = page.cover_url.clone() {
                let wanted = wanted.clone();
                shared.load_image(url, covers::WIDE, move |app, art| {
                    let client = app.global::<Client>();
                    if let Some(art) = art.filter(|_| client.get_artist_uri() == wanted) {
                        client.set_artist_tint(art.tint);
                        client.set_artist_cover(Image::from_rgb8(art.pixels));
                    }
                });
            }
            with(|pages| pages.artist = Some(page));
        },
    );
}

pub(super) fn show_followed(app: &App) {
    let client = client(app);
    client.set_artist_followed(account::is_saved(&client.get_artist_uri()));
}

/// The artist of the page as something to save.
pub fn shown_artist(app: &App) -> Entry {
    let client = client(app);
    let cover_url = with(|pages| pages.artist.as_ref().and_then(|a| a.cover_url.clone()));
    Entry {
        uri: client.get_artist_uri().into(),
        kind: Kind::Artist,
        title: client.get_artist().into(),
        cover_url,
        ..Default::default()
    }
}
