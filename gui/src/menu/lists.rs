//! The menus of an open list.

use super::*;

/// Asks before anything goes.
pub fn tidy_menu(app: &App, id: i32) {
    let Some(list) = library::find(id) else {
        return;
    };
    let icons = app.global::<Icons>();
    let text = match library::doubles(id) {
        1 => "Remove 1 song that is there twice".to_string(),
        doubles => format!("Remove {doubles} songs that are there more than once"),
    };
    let mut menu = Menu(Vec::new());
    menu.add("yes", icons.get_remove(), &text);
    menu.add("no", icons.get_list(), "Keep them");
    let sheet = app.global::<Sheet>();
    sheet.set_cover(list.cover);
    sheet.set_title(list.title);
    sheet.set_subtitle("The first of each stays".into());
    menu.show(app, Target::Tidy(id));
}

/// Lets the user choose another cover for an own playlist.
pub fn change_cover(c: &Rc<Controller>, uri: &str) {
    let (c, uri) = (c.clone(), uri.to_string());
    if !account::own_playlists().iter().any(|own| own.uri == uri) {
        return;
    }
    platform::choose_picture(move |file| {
        let Some(app) = c.app.upgrade() else { return };
        let jpeg = match artwork::as_cover(&file) {
            Ok(jpeg) => jpeg,
            Err(e) => return app.set_message(e.into()),
        };
        app.set_notice("Changing the cover…".into());
        let (asked, worker) = (uri.clone(), c.worker.handle());
        c.worker.ask(
            move |source| async move { source.set_cover(&asked, jpeg).await },
            move |app, answer| {
                let url = match answer {
                    Ok(url) => url,
                    Err(e) => return app.set_message(e.into()),
                };
                account::set_cover(&uri, &url);
                pages::library_changed(app);
                app.set_notice("Cover changed".into());
                let Some(id) = library::by_address(&uri) else {
                    return;
                };
                library::set_source(app, id, &uri, Some(url.clone()));
                worker.load_image(url, covers::WIDE, move |app, art| {
                    let Some(art) = art else { return };
                    library::update(app, id, |list| {
                        list.tint = art.tint;
                        list.cover = slint::Image::from_rgb8(art.pixels);
                    });
                });
            },
        );
    });
}

pub fn collection_menu(app: &App, id: i32) {
    let Some(collection) = library::find(id) else {
        return;
    };
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    let uri = collection.uri.as_str();
    let own = account::own_playlists().iter().any(|own| own.uri == uri);
    let opened = app.get_page() == crate::Page::Collection && app.get_open().id == id;
    let saveable = !uri.is_empty() && uri != LIKED_SONGS;
    if saveable && !own && Kind::of(uri) != Some(Kind::Track) {
        if account::is_saved(uri) {
            menu.add("unsave", icons.get_added(), "Remove from Your Library");
        } else {
            menu.add("save", icons.get_add(), "Add to Your Library");
        }
    }
    menu.add_next(&icons);
    menu.add("queue", icons.get_queue(), "Add to queue");
    if opened {
        menu.add("list", icons.get_add_to_list(), "Add to other playlist");
        menu.add("find", icons.get_search(), "Search in this list");
        if collection.kind == "Playlist" || collection.kind == "Album" {
            menu.add("sort", icons.get_grip(), "Sort by");
        }
        if may_edit(&collection) {
            menu.add("edit", icons.get_edit(), "Change the order");
        }
    }
    if account::is_saved(uri) {
        menu.add_marks(&icons, uri);
    }
    if collection.kind == "Album" {
        menu.add("drama", icons.get_book(), "Audio drama");
        menu.mark_last(drama::is(uri, &collection.artist));
    }
    if may_stow(uri) {
        menu.add("stow", icons.get_folder(), "Move to a folder");
    }
    if own {
        menu.add("invite", icons.get_people(), "Invite people");
        menu.add("access", icons.get_lock(), "Who can see this");
        menu.add("rename", icons.get_edit(), "Rename");
        menu.add("cover", icons.get_picture(), "Change the cover");
        if library::doubles(id) > 0 {
            menu.add("tidy", icons.get_list(), "Remove duplicates");
        }
    }
    if !collection.done && !collection.busy && opened {
        let text = match collection.size.as_str() {
            "" => "Download all".to_string(),
            size => format!("Download all ({size})"),
        };
        menu.add("all", icons.get_download(), &text);
    }
    if opened {
        menu.add("select", icons.get_select(), "Select songs");
    }
    menu.add_away(&icons, uri);
    if matches!(collection.kind.as_str(), "Playlist" | "Podcast" | "Artist") && !uri.is_empty() {
        menu.add(
            "follow",
            icons.get_download(),
            "Always download new songs (beta)",
        );
        if let Some(action) = menu.0.last_mut() {
            action.active = collection.follow;
        }
    }
    menu.add("format", icons.get_format(), "Format of downloads");
    menu.add("quality", icons.get_quality(), "Quality of downloads");
    if collection.saved {
        menu.add("folder", icons.get_folder(), "Open folder");
    }
    if !collection.busy && library::is_kept(id) {
        menu.add("remove", icons.get_remove(), "Remove from this app");
    }
    if own {
        menu.add("delete", icons.get_remove(), "Delete playlist");
    }
    if saveable {
        menu.add("keep-cover", icons.get_picture(), "Save cover as picture");
        menu.add("share", icons.get_share(), "Share");
    }
    let sheet = app.global::<Sheet>();
    sheet.set_cover(collection.cover);
    sheet.set_title(collection.title);
    sheet.set_subtitle(if collection.artist.is_empty() {
        collection.kind
    } else {
        collection.artist
    });
    menu.show(app, Target::Collection(id));
}

/// Asks before a playlist goes. The sheet still shows its cover and name.
pub fn delete_playlist_menu(app: &App, entry: Entry, id: Option<i32>) {
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    menu.add("yes", icons.get_remove(), "Delete playlist");
    menu.add("no", icons.get_list(), "Keep it");
    let sheet = app.global::<Sheet>();
    sheet.set_subtitle("Delete this playlist?".into());
    menu.show(app, Target::DeletePlaylist(entry, id));
}

pub fn delete_playlist(c: &Rc<Controller>, app: &App, entry: &Entry, id: Option<i32>) {
    account::set_saved(c, app, entry, false);
    if let Some(id) = id {
        leave(app, id);
        library::remove(app, id);
    }
}

/// Goes back if this list is what is shown.
fn leave(app: &App, id: i32) {
    if app.get_page() == crate::Page::Collection && app.get_open().id == id {
        app.global::<crate::Client>().invoke_back();
    }
}

pub fn for_collection(c: &Rc<Controller>, app: &App, id: i32, action: &str) {
    if let Some(list) = library::find(id) {
        if action == "keep-cover" {
            artwork::keep(c, app, library::cover_url(id), &list.title);
            return;
        }
        if for_list(c, app, &list.uri, &list.title, action) {
            return;
        }
    }
    match action {
        "drama" => {
            if let Some(list) = library::find(id) {
                let on = !drama::is(&list.uri, &list.artist);
                drama::set(app, &list.uri, &list.artist, on);
            }
        }
        "next" => {
            if let Some((_, items)) = library::items(id) {
                enqueue_next(app, items.into_iter().map(|(_, item)| item).collect());
            }
        }
        "queue" => {
            if let Some((_, items)) = library::items(id) {
                enqueue(app, items.into_iter().map(|(_, item)| item).collect());
            }
        }
        "save" | "unsave" => {
            if let Some(entry) = pages::list_entry(id) {
                account::set_saved(c, app, &entry, action == "save");
            }
        }
        "delete" => {
            if let Some(entry) = pages::list_entry(id) {
                delete_playlist_menu(app, entry, Some(id));
            }
        }
        "rename" => {
            if let Some(list) = library::find(id) {
                rename(c, app, &list.uri, &list.title);
            }
        }
        "list" => {
            if let Some((_, items)) = library::items(id) {
                let songs = items.into_iter().map(|(_, item)| item.uri).collect();
                playlist_menu(app, songs);
            }
        }
        "stow" => {
            if let Some(list) = library::find(id) {
                stow_menu(app, &list.uri, &list.title);
            }
        }
        "find" => app.global::<crate::Client>().set_finding(true),
        "sort" => sort_menu(app, id),
        "edit" => {
            tempo::sort(c, app, id, Order::Own);
            app.global::<crate::Client>().set_editing(true);
        }
        "share" => {
            if let Some(list) = library::find(id) {
                pages::share(app, &list.uri);
            }
        }
        "all" => app.invoke_download_all(id),
        "select" => library::set_selecting(app, id, true),
        "follow" => c.toggle_follow(app, id),
        "tidy" => tidy_menu(app, id),
        "format" => app.invoke_choose_format(),
        "quality" => app.invoke_choose_quality(),
        "folder" => c.open_folder(app, id),
        "remove" => {
            leave(app, id);
            library::remove(app, id);
        }
        _ => {}
    }
}
