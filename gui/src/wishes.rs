//! What listeners have long asked Spotify for: songs and artists that never
//! play. UI thread only.

use std::cell::RefCell;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use spotiplayer_core::browse::{Kind, Link};
use spotiplayer_player::Item;

use crate::account::{load, save};
use crate::{library, pages, App, Controller, Wishes};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Blocked {
    uri: String,
    name: String,
}

#[derive(Default)]
struct State {
    blocked: Vec<Blocked>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

pub fn restore() {
    STATE.with_borrow_mut(|state| {
        state.blocked = load("blocked.json");
    });
}

/// What goes into a backup.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    blocked: Vec<Blocked>,
    /// Up to 2.1 it was in here.
    #[serde(skip_serializing)]
    pub diary: crate::diary::Diary,
}

pub fn kept() -> Kept {
    STATE.with_borrow(|state| Kept {
        blocked: state.blocked.clone(),
        ..Default::default()
    })
}

/// Takes over what the account says.
pub fn replace(app: &App, kept: Kept) {
    STATE.with_borrow_mut(|state| {
        state.blocked = kept.blocked;
        save("blocked.json", &state.blocked);
    });
    show_blocked(app);
}

/// Adds a backup to what is here. The same one twice changes nothing.
pub fn merge(app: &App, kept: Kept) {
    STATE.with_borrow_mut(|state| {
        for blocked in kept.blocked {
            if !state.blocked.iter().any(|known| known.uri == blocked.uri) {
                state.blocked.push(blocked);
            }
        }
        save("blocked.json", &state.blocked);
    });
    show_blocked(app);
}

// Songs and artists that never play.

fn artists_of(uri: &str) -> Vec<Link> {
    library::links(uri).map_or_else(Vec::new, |links| links.artists)
}

fn matches(blocked: &[Blocked], item: &Item, artists: &[Link]) -> bool {
    blocked.iter().any(|blocked| {
        blocked.uri == item.uri
            || artists.iter().any(|artist| artist.uri == blocked.uri)
            // Without the details there are only the names.
            || (artists.is_empty()
                && Kind::of(&blocked.uri) == Some(Kind::Artist)
                && item.artist.split(", ").any(|name| name == blocked.name))
    })
}

pub fn is_blocked(uri: &str) -> bool {
    STATE.with_borrow(|state| state.blocked.iter().any(|blocked| blocked.uri == uri))
}

/// Whether this should not play unless the user picks it.
pub fn avoids(item: &Item) -> bool {
    STATE.with_borrow(|state| {
        !state.blocked.is_empty() && matches(&state.blocked, item, &artists_of(&item.uri))
    })
}

pub fn set_blocked(app: &App, uri: &str, name: &str, on: bool) {
    STATE.with_borrow_mut(|state| {
        state.blocked.retain(|blocked| blocked.uri != uri);
        if on {
            let (uri, name) = (uri.into(), name.into());
            state.blocked.push(Blocked { uri, name });
        }
        save("blocked.json", &state.blocked);
    });
    show_blocked(app);
}

fn show_blocked(app: &App) {
    let names = STATE.with_borrow(|state| {
        let names = state.blocked.iter();
        names
            .map(|blocked| match Kind::of(&blocked.uri) {
                Some(Kind::Artist) => format!("{} (artist)", blocked.name).into(),
                _ => blocked.name.as_str().into(),
            })
            .collect::<Vec<SharedString>>()
    });
    let names = ModelRc::new(VecModel::from(names));
    app.global::<Wishes>().set_blocked(names);
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    restore();
    show_blocked(app);
    let wishes = app.global::<Wishes>();
    let weak = app.as_weak();
    wishes.on_unblock(move |index| {
        let uri = STATE.with_borrow(|state| {
            let blocked = state.blocked.get(index as usize);
            blocked.map(|blocked| blocked.uri.clone())
        });
        if let (Some(app), Some(uri)) = (weak.upgrade(), uri) {
            set_blocked(&app, &uri, "", false);
        }
    });
    let (weak, c) = (app.as_weak(), controller.clone());
    wishes.on_toggle_podcasts(move || {
        c.change_settings(|settings| settings.hide_podcasts = !settings.hide_podcasts);
        if let Some(app) = weak.upgrade() {
            let hidden = c.settings.borrow().hide_podcasts;
            app.global::<Wishes>().set_hide_podcasts(hidden);
            pages::podcasts_changed(&app);
        }
    });
    let hidden = controller.settings.borrow().hide_podcasts;
    wishes.set_hide_podcasts(hidden);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(uri: &str, artist: &str) -> Item {
        Item {
            uri: uri.into(),
            title: uri.to_uppercase(),
            artist: artist.into(),
            ..Default::default()
        }
    }

    fn link(name: &str) -> Link {
        Link {
            uri: format!("spotify:artist:{name}"),
            name: name.into(),
        }
    }

    #[test]
    fn avoids_songs_and_artists() {
        let artist = |name: &str| Blocked {
            uri: link(name).uri,
            name: name.into(),
        };
        let blocked = [
            Blocked {
                uri: "x".into(),
                name: "X".into(),
            },
            artist("ada"),
        ];
        assert!(matches(&blocked, &song("x", "eve"), &[]));
        assert!(!matches(&blocked, &song("y", "eve"), &[]));
        assert!(matches(&blocked, &song("y", "eve, ada"), &[]));
        assert!(matches(&blocked, &song("y", ""), &[link("ada")]));
        // Another artist with the same name.
        let other = Link {
            uri: "spotify:artist:other".into(),
            name: "ada".into(),
        };
        assert!(!matches(&blocked, &song("y", "ada"), &[other]));
    }
}
