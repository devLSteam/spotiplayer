//! What else is known about the song: its artist, tempo and lyrics.

use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Image};
use spotiplayer_core::browse::{Entry, Kind};
use spotiplayer_core::{browse, Client, Job};
use spotiplayer_player::Item;

use super::lyrics::load_lyrics;
use super::{current, with};
use crate::{account, canvas, covers, library, tempo, App, Controller, Playback};

/// Gets the words and the artist, but only while the big player shows them.
pub(super) const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub fn find_tempo(uri: &str) {
    with(|state| state.engine.find_tempo(uri.into()));
}

pub(super) fn load_extras(c: &Rc<Controller>, app: &App) {
    let Some(item) = current() else { return };
    canvas::show(c, app, &item.uri);
    let next = with(|state| {
        let next = state.next.iter().take(Client::DETAILS);
        next.map(|item| item.uri.clone()).collect()
    });
    tempo::look_up(c, app, &item.uri, next.unwrap_or_default());
    load_lyrics(c, app, &item);
    load_about(c, app, item);
}

fn load_about(c: &Rc<Controller>, app: &App, item: Item) {
    let new = with(|state| {
        let new = state.about_of != item.uri;
        state.about_of.clone_from(&item.uri);
        new
    });
    if new != Some(true) {
        return;
    }
    if Kind::of(&item.uri) != Some(Kind::Track) {
        with(|state| state.about = None);
        app.global::<Playback>().set_about_name(Default::default());
        return;
    }
    if !app.get_signed_in() {
        return;
    }
    let artist = library::links(&item.uri).and_then(|links| links.artists.into_iter().next());
    let known = with(|state| state.about.as_ref().map(|about| about.uri.clone())).flatten();
    if let Some(artist) = &artist {
        if known.as_ref() == Some(&artist.uri) {
            return;
        }
    }
    // Not the one of the last song in the meantime.
    show_about(app, None);
    let uri = item.uri.clone();
    c.worker.ask_kept(
        format!("about {uri}"),
        MONTH,
        move |source| async move {
            let artist = match artist {
                Some(artist) => Some(artist.uri),
                // Not known for what was queued before the last start.
                None => {
                    let job: Job = Job::of(&uri)?;
                    let details = source.details(&[job]).await?;
                    let details = details.into_iter().next().flatten();
                    details.and_then(|d| Some(d.artists.into_iter().next()?.uri))
                }
            };
            match artist {
                Some(artist) => source.about(&artist).await.map(Some),
                None => Ok(None),
            }
        },
        move |app, answer| {
            if with(|state| state.about_of == item.uri) == Some(true) {
                show_about(app, answer.ok().flatten());
            }
        },
    );
}

fn show_about(app: &App, page: Option<browse::ArtistPage>) {
    let playback = app.global::<Playback>();
    let page = page.unwrap_or_default();
    playback.set_about_uri(page.uri.as_str().into());
    playback.set_about_name(page.name.as_str().into());
    playback.set_about_text(page.about.as_str().into());
    playback.set_about_followed(account::is_saved(&page.uri));
    playback.set_about_cover(Image::default());
    let entry = Entry {
        uri: page.uri.clone(),
        kind: Kind::Artist,
        title: page.name,
        cover_url: page.cover_url.clone(),
        ..Default::default()
    };
    with(|state| state.about = Some(entry).filter(|artist| !artist.uri.is_empty()));
    let worker = with(|state| state.controller.worker.handle());
    if let (Some(url), Some(worker)) = (page.cover_url, worker) {
        worker.load_image(url, covers::WIDE, move |app, art| {
            let playback = app.global::<Playback>();
            if let Some(art) = art.filter(|_| playback.get_about_uri() == page.uri) {
                playback.set_about_cover(Image::from_rgb8(art.pixels));
            }
        });
    }
}
