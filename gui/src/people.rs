//! The artists of what plays, to pick one from, and what friends listen to.
//! UI thread only.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Model, ModelRc, VecModel};
use spotiplayer_core::browse::{Entry, Kind, Link};
use spotiplayer_core::people::{user_name, Activity};
use spotiplayer_core::Job;

use crate::covers::{self, EntryModel, Row};
use crate::store::Links;
use crate::{
    account, boards, library, menu, notes, pages, playback, App, Bubble, Client, Controller,
    People, Playback,
};

/// They are looked at whenever the menu opens, but not asked for that often.
const FRESH: Duration = Duration::from_secs(2 * 60);
const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);

thread_local! {
    static ARTISTS: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static FACES: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static SONGS: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static BUBBLES: Rc<VecModel<Bubble>> = Rc::default();
    static FRIENDS: RefCell<Vec<Activity>> = const { RefCell::new(Vec::new()) };
}

pub fn connect(app: &App, c: &Rc<Controller>) {
    let people = app.global::<People>();
    people.set_artists(ModelRc::from(ARTISTS.with(Rc::clone)));
    people.set_friends(ModelRc::from(FACES.with(Rc::clone)));
    people.set_songs(ModelRc::from(SONGS.with(Rc::clone)));
    people.set_bubbles(ModelRc::from(BUBBLES.with(Rc::clone)));
    on!(people.on_visit, c, |c, app, artist| {
        app.global::<People>().set_choosing(false);
        pages::open_uri(&c, &app, &artist.uri, &artist.title)
    });
    on!(people.on_follow, c, |c, app, artist| {
        let row = ARTISTS.with(|model| model.rows());
        if let Some(row) = row.into_iter().find(|row| artist.uri == row.entry.uri) {
            account::set_saved(&c, &app, &row.entry, !artist.saved);
            show_followed();
        }
    });
    on!(people.on_friend, c, |c, app, friend| {
        if notes::open(&app, &friend.uri) {
            return;
        }
        app.global::<Client>().set_drawer(false);
        menu::entry_menu(&app, &friend)
    });
    let playback = app.global::<Playback>();
    on!(playback.on_open_album, c, |c, app| with_links(
        &c,
        &app,
        |c, app, links| {
            if let Some(album) = &links.album {
                pages::open_uri(c, app, &album.uri, &album.name);
            }
        }
    ));
    on!(playback.on_open_artists, c, |c, app| with_links(
        &c,
        &app,
        |c, app, links| match links.artists.as_slice() {
            [] => {}
            [one] => pages::open_uri(c, app, &one.uri, &one.name),
            several => choose(c, app, several),
        }
    ));
}

/// Where the song that plays comes from. Episodes only have their podcast.
fn with_links(
    c: &Rc<Controller>,
    app: &App,
    then: impl Fn(&Rc<Controller>, &App, &Links) + Clone + Send + 'static,
) {
    let Some(item) = playback::current() else {
        return;
    };
    let Some(job) = Job::of(&item.uri)
        .ok()
        .filter(|_| Kind::of(&item.uri) == Some(Kind::Track))
    else {
        app.global::<Playback>().invoke_open_context();
        return;
    };
    if let Some(links) = library::links(&item.uri).filter(|links| links.album.is_some()) {
        then(c, app, &links);
        return;
    }
    // Not known for what was queued before the last start.
    c.worker.ask_kept(
        format!("links {}", item.uri),
        MONTH,
        move |source| async move {
            let details = source.details(&[job]).await?.into_iter().next().flatten();
            Ok(details.map_or_else(Links::default, |details| Links {
                album: details.album,
                artists: details.artists,
                ..Default::default()
            }))
        },
        move |app, answer: Result<Links, String>| match answer {
            Ok(links) => playback::with_controller(|c| then(c, app, &links)),
            Err(e) => app.set_message(e.into()),
        },
    );
}

fn choose(c: &Rc<Controller>, app: &App, artists: &[Link]) {
    let row = |artist: &Link| Row {
        entry: Entry {
            uri: artist.uri.clone(),
            kind: Kind::Artist,
            title: artist.name.clone(),
            ..Default::default()
        },
        saved: account::is_saved(&artist.uri),
        ..Default::default()
    };
    ARTISTS.with(|model| model.set(artists.iter().map(row).collect()));
    app.global::<People>().set_choosing(true);
    let uris: Vec<String> = artists.iter().map(|artist| artist.uri.clone()).collect();
    c.worker.ask_kept(
        format!("pictures {}", uris.join(" ")),
        MONTH,
        move |source| async move { source.pictures(&uris).await },
        |_app, answer: Result<HashMap<String, String>, String>| {
            let Ok(pictures) = answer else { return };
            change(|row| {
                if let Some(url) = pictures.get(&row.entry.uri) {
                    row.entry.cover_url = Some(url.clone());
                }
            });
        },
    );
}

fn change(what: impl Fn(&mut Row)) {
    ARTISTS.with(|model| {
        let mut rows = model.rows();
        rows.iter_mut().for_each(what);
        model.set(rows);
    });
}

fn show_followed() {
    change(|row| row.saved = account::is_saved(&row.entry.uri));
}

/// Asks what friends listen to, as the menu with them opens.
pub fn load_friends(c: &Rc<Controller>, app: &App) {
    if !app.get_signed_in() {
        return;
    }
    // As the page of them does.
    c.worker.ask_kept(
        format!("board {}", boards::FRIENDS),
        FRESH,
        |source| async move { source.friends().await },
        |_app, answer| {
            if let Ok(friends) = answer {
                keep_friends(friends);
            }
        },
    );
}

pub fn keep_friends(friends: Vec<Activity>) {
    FRIENDS.set(friends);
    show_friends_row();
}

/// Those with a note first, also if nobody knows what they listen to.
fn in_row(mut friends: Vec<Activity>, authors: Vec<Entry>) -> Vec<Activity> {
    let mut all: Vec<Activity> = Vec::new();
    for author in authors {
        let name = user_name(&author.uri);
        let at = friends.iter().position(|f| user_name(&f.uri) == name);
        all.push(match at {
            Some(at) => friends.remove(at),
            None => Activity {
                uri: author.uri,
                name: author.title,
                cover_url: author.cover_url,
                ..Default::default()
            },
        });
    }
    all.extend(friends);
    all
}

pub fn show_friends_row() {
    let friends = in_row(FRIENDS.with_borrow(Clone::clone), notes::authors());
    let face = |friend: &Activity| Row {
        entry: Entry {
            uri: friend.uri.clone(),
            kind: Kind::Profile,
            title: friend.name.clone(),
            cover_url: friend.cover_url.clone(),
            ..Default::default()
        },
        note: [friend.title.as_str(), friend.artist.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" • "),
        busy: friend.playing,
        ..Default::default()
    };
    let song = |friend: &Activity| Row {
        entry: Entry {
            uri: friend.track.clone(),
            kind: Kind::Track,
            cover_url: friend.track_cover.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    let bubbles: Vec<Bubble> = friends.iter().map(|f| notes::bubble_of(&f.uri)).collect();
    BUBBLES.with(|model| {
        if !model.iter().eq(bubbles.iter().cloned()) {
            model.set_vec(bubbles);
        }
    });
    // The songs first, as the row looks them up by its place.
    SONGS.with(|model| model.set(friends.iter().map(song).collect()));
    FACES.with(|model| model.set(friends.iter().map(face).collect()));
}

/// What somebody listens to.
pub fn activity_of(uri: &str) -> Option<Activity> {
    FRIENDS.with_borrow(|friends| friends.iter().find(|friend| friend.uri == uri).cloned())
}

/// After signing out.
pub fn forget() {
    keep_friends(Vec::new());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puts_notes_first_and_nobody_twice() {
        let friend = |name: &str, title: &str| Activity {
            uri: format!("spotify:user:{name}"),
            title: title.into(),
            ..Default::default()
        };
        let author = |name: &str| Entry {
            uri: format!("spotify:user:{name}"),
            title: name.into(),
            ..Default::default()
        };
        let friends = vec![friend("ida", "A"), friend("max%2E1", "B")];
        let row = in_row(friends, vec![author("nora"), author("max.1")]);
        let titles: Vec<&str> = row.iter().map(|friend| friend.title.as_str()).collect();
        assert_eq!(titles, ["", "B", "A"]);
        assert_eq!(row[0].name, "nora");
    }
}
