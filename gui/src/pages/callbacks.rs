//! What the buttons of the pages do.

use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, Timer};
use spotiplayer_core::browse::{Edit, Found};

use super::artist::{show_followed, shown_artist};
use super::home::{load_home, show_home};
use super::playlists::{ask_name, create_folder, create_playlist, edit_playlist};
use super::saved::show_library;
use super::search::{search, show_hits, show_searches};
use super::{
    back, client, enqueue, go, open_entry, open_folder, open_uri, play_entry, refresh_account,
    share, show, show_open, show_recent, shown_list, signed_in, with, Pages, Place, PAGES,
};
use crate::covers::EntryModel;
use crate::{
    account, boards, covers, library, App, Client, Controller, Page, Preferences, Prompt, YouTube,
};

pub fn connect(app: &App, c: &Rc<Controller>) {
    let pages = Pages {
        way: vec![Place::Tab(0)],
        tiles: EntryModel::new(covers::ROW),
        library: EntryModel::new(covers::CARD / 2),
        found: EntryModel::new(covers::ROW),
        searches: EntryModel::new(covers::ROW),
        recent: EntryModel::new(covers::CARD / 2),
        shelves: Vec::new(),
        artist_shelves: Vec::new(),
        asked: false,
        episodes: Vec::new(),
        similar: None,
        typing: Timer::default(),
        search: 0,
        found_id: 0,
        hits: Found::default(),
        artist: None,
        refreshing: false,
        library_y: 0.0,
    };
    let client = client(app);
    client.set_tiles(ModelRc::from(pages.tiles.clone()));
    client.set_library(ModelRc::from(pages.library.clone()));
    client.set_found(ModelRc::from(pages.found.clone()));
    client.set_searches(ModelRc::from(pages.searches.clone()));
    client.set_recent(ModelRc::from(pages.recent.clone()));
    PAGES.set(Some(pages));
    show_searches();
    let shared = c.worker.handle();
    covers::on_load(move |url, size| {
        shared.load_image(url.clone(), size, move |_, art| {
            covers::loaded(url, size, art)
        });
    });

    let board = app.global::<crate::Board>();
    let (shared, weak) = (c.clone(), app.as_weak());
    board.on_load_categories(move || {
        if let Some(app) = weak.upgrade() {
            boards::load_categories(&shared, &app);
        }
    });
    let (shared, weak) = (c.clone(), app.as_weak());
    board.on_act(move |action| {
        if let Some(app) = weak.upgrade() {
            boards::chosen(&shared, &app, &action);
        }
    });

    connect_ways(app, c);
    connect_account(app, c);
    connect_library(app, c);
    connect_search(app, c);
    connect_opened(app, c);
}

/// Opening pages, and the way back.
fn connect_ways(app: &App, c: &Rc<Controller>) {
    let client = client(app);
    on!(client.on_open, c, |c, app, entry| open_entry(
        &c, &app, &entry
    ));
    on!(client.on_play, c, |c, app, entry| play_entry(
        &c, &app, &entry
    ));
    on!(client.on_menu, c, |c, app, entry| crate::menu::entry_menu(
        &app, &entry
    ));
    let finds = |name: slint::SharedString, words: slint::SharedString| {
        let name = name.to_lowercase();
        words
            .to_lowercase()
            .split_whitespace()
            .all(|word| name.contains(word))
    };
    app.global::<Preferences>().on_matches(finds);
    app.global::<crate::Social>().on_finds(finds);
    on!(client.on_back, c, |c, app| back(&c, &app));
    on!(client.on_visit, c, |c, app, page| {
        let place = match page {
            Page::Recent => Place::Recent,
            Page::Listening => {
                crate::usage::used("statistics");
                Place::Listening
            }
            Page::Downloads => Place::Downloads,
            Page::Settings => Place::Settings,
            _ => Place::Tab(0),
        };
        go(&c, &app, place)
    });
    on!(client.on_switch_tab, c, |c, app, tab| {
        covers::retry();
        with(|pages| pages.way = vec![Place::Tab(tab)]);
        // The page comes from where its tab is.
        let way = if tab < app.global::<Client>().get_tab() {
            -1
        } else {
            1
        };
        app.global::<crate::Motion>().set_way(way);
        app.global::<Client>().set_tab(tab);
        show(&c, &app, &Place::Tab(tab))
    });
    on!(client.on_show_home, c, |c, app| {
        show_home(&app);
        signed_in(&c, &app);
        load_home(&c, &app)
    });
    on!(client.on_show_recent, c, |c, app| show_recent());
    on!(client.on_open_page, c, |c, app, uri| {
        let own = uri.is_empty().then(boards::own_profile);
        let uri = own.unwrap_or(uri.into());
        // Not known before the first look at the account.
        if !uri.is_empty() {
            open_uri(&c, &app, &uri, "")
        }
    });
    on!(client.on_paste_link, c, |c, app| {
        let c2 = c.clone();
        let (title, example) = match app.global::<YouTube>().get_alone() {
            true => ("Add a YouTube link", "https://music.youtube.com/…"),
            false => ("Add a Spotify link", "https://open.spotify.com/…"),
        };
        ask_name(&app, title, "Add", "", move |app, text| {
            c2.add_links(app, &text)
        });
        app.global::<Prompt>().set_placeholder(example.into())
    });
    on!(client.on_enqueue, c, |c, app, uri| enqueue(&c, &app, &uri));
}

/// The account, and what the menu at the left opens.
fn connect_account(app: &App, c: &Rc<Controller>) {
    let client = client(app);
    on!(client.on_start_blend, c, |c, app| crate::sharing::blend(
        &c, &app
    ));
    on!(
        client.on_toggle_private,
        c,
        |c, app| crate::private::toggle(&app)
    );
    on!(client.on_show_drawer, c, |c, app| {
        crate::private::show(&app);
        crate::people::load_friends(&c, &app);
        crate::notes::opened(&c, &app)
    });
    on!(client.on_show_all, c, |c, app, uri| {
        let artist = app.global::<Client>().get_artist();
        open_uri(&c, &app, &uri, &artist)
    });
    on!(client.on_refresh, c, |c, app| {
        if app.get_signed_in() || app.global::<YouTube>().get_alone() {
            refresh_account(&c, &app, true)
        } else {
            app.invoke_login()
        }
    });
    on!(client.on_start_jam, c, |c, app| crate::jam::show(&c, &app));
    crate::jam::connect(app, c);
}

/// Your Library and its folders.
fn connect_library(app: &App, c: &Rc<Controller>) {
    let client = client(app);
    on!(client.on_close_folder, c, |c, app| match app.get_wide() {
        true => open_folder(&app, ""),
        false => back(&c, &app),
    });
    on!(client.on_show_library, c, |c, app| {
        show_library(&app);
        refresh_account(&c, &app, false)
    });
    on!(client.on_new_playlist, c, |c, app| create_playlist(
        &c,
        &app,
        Vec::new()
    ));
    on!(client.on_new_folder, c, |c, app| create_folder(
        &c, &app, None
    ));
    on!(client.on_folder_menu, c, |c, app| {
        let uri = app.global::<Client>().get_folder();
        crate::menu::folder_menu(&app, &uri)
    });
}

/// Search.
fn connect_search(app: &App, c: &Rc<Controller>) {
    let client = client(app);
    on!(client.on_search, c, |c, app, text| {
        if !text.trim().is_empty() {
            crate::usage::used("search");
        }
        search(&c, &app, &text)
    });
    on!(client.on_filter_search, c, |c, app, filter| {
        app.global::<Client>().set_search_filter(filter);
        show_hits(&app)
    });
    on!(client.on_forget_searches, c, |c, app| {
        account::forget_searches();
        show_searches()
    });
}

/// The opened artist or list.
fn connect_opened(app: &App, c: &Rc<Controller>) {
    let client = client(app);
    on!(client.on_change_cover, c, |c, app, uri| {
        crate::menu::change_cover(&c, &uri)
    });
    on!(client.on_follow_artist, c, |c, app| {
        let artist = shown_artist(&app);
        let saved = account::is_saved(&artist.uri);
        account::set_saved(&c, &app, &artist, !saved);
        show_followed(&app)
    });
    on!(client.on_artist_menu, c, |c, app| crate::menu::artist_menu(
        &app
    ));
    on!(client.on_save_open, c, |c, app| {
        let list = shown_list(&app);
        let saved = account::is_saved(&list.uri);
        account::set_saved(&c, &app, &list, !saved);
        show_open(&app, app.get_open().id)
    });
    on!(client.on_share_open, c, |c, app| share(
        &app,
        &app.get_open().uri
    ));
    on!(client.on_open_artist_of, c, |c, app, id| {
        let artist = library::first_track(id)
            .and_then(|uri| library::links(&uri))
            .and_then(|links| links.artists.into_iter().next());
        if let Some(artist) = artist {
            open_uri(&c, &app, &artist.uri, &artist.name)
        }
    });
    on!(client.on_sort_open, c, |c, app| crate::menu::sort_menu(
        &app,
        app.get_open().id
    ));
    on!(client.on_find_tracks, c, |c, app, text| library::filter(
        &app, &text
    ));
    on!(client.on_move_track, c, |c, app, from, to| {
        let id = app.get_open().id;
        if let Some(uri) = library::move_track(id, from as usize, to as usize) {
            let (from, to) = (from as usize, to as usize);
            edit_playlist(&c, id, Edit::Move { from, to, uri })
        }
    });
}
