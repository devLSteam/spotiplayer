//! The menus of what pages show: albums, artists, playlists and the like.

use super::*;

/// After holding something in a list.
pub fn entry_menu(app: &App, entry: &crate::Entry) {
    if entry.id > 0 {
        collection_menu(app, entry.id);
        return;
    }
    let kind = Kind::of(&entry.uri).unwrap_or_default();
    if kind == Kind::Category {
        return;
    }
    if kind == Kind::Folder {
        folder_menu(app, &entry.uri);
        return;
    }
    let subtitle = entry.subtitle.rsplit(" • ").next().unwrap_or_default();
    let sheet = app.global::<Sheet>();
    sheet.set_cover(entry.cover.clone());
    sheet.set_title(entry.title.clone());
    sheet.set_subtitle(entry.subtitle.clone());
    let entry = Entry {
        uri: entry.uri.to_string(),
        kind,
        title: entry.title.to_string(),
        // Lists show the kind when there is no name.
        subtitle: match subtitle {
            text if text == kind.name() => String::new(),
            text => text.to_string(),
        },
        cover_url: account::read(|library| {
            let mut entries = library.entries.iter();
            entries
                .find(|known| entry.uri == known.uri)
                .and_then(|known| known.cover_url.clone())
        }),
        added_at: 0,
    };
    for_anything(app, entry);
}

pub fn artist_menu(app: &App) {
    let artist = pages::shown_artist(app);
    let sheet = app.global::<Sheet>();
    sheet.set_cover(app.global::<crate::Client>().get_artist_cover());
    sheet.set_title(artist.title.as_str().into());
    sheet.set_subtitle("Artist".into());
    for_anything(app, artist);
}

/// Somebody, not at a place of the pages.
pub fn person_menu(app: &App, person: Entry) {
    let sheet = app.global::<Sheet>();
    sheet.set_cover(Default::default());
    sheet.set_title(person.title.as_str().into());
    sheet.set_subtitle(Kind::Profile.name().into());
    for_anything(app, person);
}

pub fn for_anything(app: &App, entry: Entry) {
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    if entry.kind == Kind::Profile {
        if let Some(activity) = people::activity_of(&entry.uri) {
            if !activity.title.is_empty() {
                menu.add(
                    "friend-song",
                    icons.get_play(),
                    &format!("Play {}", activity.title),
                );
            }
            if !activity.context_name.is_empty() {
                let text = format!("Go to {}", activity.context_name);
                menu.add("friend-list", icons.get_list(), &text);
            }
        }
        if notes::friends().is_some() {
            menu.add("message", icons.get_message(), "Message");
        }
        menu.add("profile", icons.get_artist(), "Go to profile");
        menu.add("share", icons.get_share(), "Share");
        menu.show(app, Target::Entry(entry));
        return;
    }
    let own = account::own_playlists()
        .iter()
        .any(|own| own.uri == entry.uri);
    let follow = matches!(entry.kind, Kind::Artist | Kind::Podcast);
    if entry.uri != LIKED_SONGS && entry.kind != Kind::Episode {
        match (account::is_saved(&entry.uri), follow) {
            (true, true) => menu.add("unsave", icons.get_added(), "Stop following"),
            (false, true) => menu.add("save", icons.get_add(), "Follow"),
            (true, false) if own => menu.add("delete", icons.get_remove(), "Delete playlist"),
            (true, false) => menu.add("unsave", icons.get_added(), "Remove from Your Library"),
            (false, false) => menu.add("save", icons.get_add(), "Add to Your Library"),
        }
    }
    if account::is_saved(&entry.uri) {
        menu.add_marks(&icons, &entry.uri);
    }
    if may_stow(&entry.uri) {
        menu.add("stow", icons.get_folder(), "Move to a folder");
    }
    if own {
        menu.add("invite", icons.get_people(), "Invite people");
        menu.add("access", icons.get_lock(), "Who can see this");
        menu.add("rename", icons.get_edit(), "Rename");
        menu.add("cover", icons.get_picture(), "Change the cover");
    }
    if entry.kind == Kind::Artist {
        menu.add("all", icons.get_download(), "Show all songs to download");
    }
    menu.add_away(&icons, &entry.uri);
    if entry.kind == Kind::Artist {
        if wishes::is_blocked(&entry.uri) {
            menu.add("allow", icons.get_block(), "Play this artist again");
        } else {
            menu.add("block", icons.get_block(), "Never play this artist");
        }
    }
    if entry.uri != LIKED_SONGS {
        menu.add("keep-cover", icons.get_picture(), "Save cover as picture");
        menu.add("share", icons.get_share(), "Share");
    }
    menu.show(app, Target::Entry(entry));
}

pub fn for_entry(c: &Rc<Controller>, app: &App, entry: &Entry, action: &str) {
    if for_list(c, app, &entry.uri, &entry.title, action) {
        return;
    }
    match action {
        "friend-song" | "friend-list" => {
            let Some(activity) = people::activity_of(&entry.uri) else {
                return;
            };
            if action == "friend-song" {
                pages::play_address(c, app, &activity.track, &activity.title);
            } else {
                pages::open_uri(c, app, &activity.context, &activity.context_name);
            }
        }
        "message" => social::open_chat(c, app, &entry.uri),
        "profile" => pages::open_uri(c, app, &entry.uri, &entry.title),
        "save" | "unsave" => account::set_saved(c, app, entry, action == "save"),
        "delete" => delete_playlist_menu(app, entry.clone(), None),
        "rename" => rename(c, app, &entry.uri, &entry.title),
        "cover" => change_cover(c, &entry.uri),
        "block" | "allow" => {
            wishes::set_blocked(app, &entry.uri, &entry.title, action == "block");
            if action == "block" {
                playback::leave_out(app);
            }
        }
        "stow" => stow_menu(app, &entry.uri, &entry.title),
        // The whole discography, as with a pasted link.
        "all" => c.add_links(app, &entry.uri),
        "share" => pages::share(app, &entry.uri),
        "keep-cover" => artwork::keep(c, app, entry.cover_url.clone(), &entry.title),
        _ => {}
    }
}

/// What any list can be asked for, wherever it is shown.
pub fn for_list(c: &Rc<Controller>, app: &App, uri: &str, title: &str, action: &str) -> bool {
    match action {
        "pin" | "unpin" => marks::set(c, app, Mark::Pinned, uri, action == "pin"),
        "ignore" | "count" => marks::set(c, app, Mark::Ignored, uri, action == "ignore"),
        "invite" => sharing::invite(c, app, uri),
        "access" => sharing::open(c, app, uri, title),
        _ => return false,
    }
    true
}

pub fn rename(c: &Rc<Controller>, app: &App, uri: &str, title: &str) {
    let (c, uri) = (c.clone(), uri.to_string());
    pages::ask_name(app, "Rename playlist", "Save", title, move |app, name| {
        let (asked, uri, title) = (uri.clone(), uri.clone(), name.clone());
        c.worker.ask(
            move |source| async move { source.edit_playlist(&asked, &Edit::Rename(name)).await },
            move |app, answer| match answer {
                Ok(()) => {
                    account::put_playlist(&uri, &title);
                    if let Some(id) = library::by_address(&uri) {
                        library::update(app, id, |list| list.title = title.into());
                    }
                    pages::library_changed(app);
                }
                Err(e) => app.set_message(e.into()),
            },
        );
        let _ = app;
    });
}
