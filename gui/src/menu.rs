//! The menus of tracks and lists.

use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, VecModel};
use spotiplayer_core::browse::{Edit, Entry, Kind, Link};
use spotiplayer_core::connect::{self, Device};
use spotiplayer_core::folders::{Folder, FolderEdit};
use spotiplayer_core::uri::LIKED_SONGS;
use spotiplayer_player::{Command, Item};

use crate::marks::Mark;
use crate::tempo::Order;
use crate::{
    account, artwork, boards, cloud, covers, drama, jam, library, marks, mix, pages, platform,
    playback, sharing, tempo, together, wishes, Action, App, Collection, Controller, Icons, Sheet,
    TrackState,
};

#[derive(Clone)]
pub enum Target {
    None,
    /// Something to play, with its row if it is from a list.
    Track(Option<i32>, Item),
    Collection(i32),
    /// Anything in a list of the phone pages, or an artist.
    Entry(Entry),
    Sleep,
    Devices(Vec<Device>),
    /// A folder of playlists.
    Folder(Folder),
    /// A playlist that goes into the folder that is picked.
    Stow(String),
    /// Playlists for this folder, one after the other.
    Fill(String),
    /// A playlist whose duplicates go, once the user agrees.
    Tidy(i32),
    /// Several devices in time.
    Together,
    /// How this list is sorted.
    Sort(i32),
    /// Who may see and change this playlist.
    Access(String),
    /// The invite to a Jam.
    Jam(String),
    /// The artist whose albums may all be dramas, or not.
    Drama(String, bool),
    /// The next episode of a drama.
    Episode(Entry),
    /// Songs that go into the playlist that is picked.
    Add(Vec<String>),
    /// How the first of these songs goes over into the second.
    Transition(String, String),
    /// An earlier day of the account.
    Day,
    /// The account goes, once the user agreed twice.
    DeleteAccount(bool),
}

thread_local! {
    static TARGET: RefCell<Target> = const { RefCell::new(Target::None) };
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let sheet = app.global::<Sheet>();
    let weak = app.as_weak();
    sheet.on_track_menu(move |id| {
        if let Some(app) = weak.upgrade() {
            track_menu(&app, id);
        }
    });
    let weak = app.as_weak();
    sheet.on_collection_menu(move |id| {
        if let Some(app) = weak.upgrade() {
            collection_menu(&app, id);
        }
    });
    let weak = app.as_weak();
    sheet.on_close(move || {
        if let Some(app) = weak.upgrade() {
            app.global::<Sheet>().set_open(false);
        }
    });
    sheet.on_set_volume(playback::set_device_volume);
    let c = controller.clone();
    sheet.on_chosen(move |action| {
        let Some(app) = c.app.upgrade() else { return };
        app.global::<Sheet>().set_open(false);
        let target = TARGET.with_borrow(Clone::clone);
        if let Some(device) = action.strip_prefix(AWAY) {
            return send_away(&c, &app, &target, device);
        }
        match target {
            Target::None => {}
            Target::Track(row, item) => for_track(&c, &app, row, &item, &action),
            Target::Collection(id) => for_collection(&c, &app, id, &action),
            Target::Entry(entry) => for_entry(&c, &app, &entry, &action),
            Target::Tidy(id) if action == "yes" => pages::tidy(&c, &app, id),
            Target::Tidy(_) => {}
            Target::Day => cloud::go_back(&c, &app, &action),
            Target::DeleteAccount(_) if action != "yes" => {}
            Target::DeleteAccount(false) => delete_menu(&app, true),
            Target::DeleteAccount(true) => cloud::delete_account(&c, &app),
            Target::Devices(_) if action == "jam" => jam::show(&c, &app),
            Target::Devices(_) if action == together::HOST => together::open(&c, &app),
            Target::Devices(devices) => playback::pick_device(&app, &devices, &action),
            Target::Sleep if action == "episode" => playback::sleep_at_end(&app),
            Target::Sleep => playback::sleep(&app, action.parse().ok()),
            Target::Folder(folder) => for_folder(&c, &app, &folder, &action),
            Target::Stow(playlist) => stow(&c, &app, playlist, &action),
            Target::Fill(folder) => {
                let edit = FolderEdit::Put {
                    playlist: action.into(),
                    folder: Some(folder.clone()),
                };
                account::edit_folders(&c, &app, edit);
                fill_menu(&app, &folder);
            }
            Target::Together => together::chosen(&c, &app, &action),
            Target::Sort(id) => {
                let order = Order::ALL.iter().find(|(_, name)| action == *name);
                if let Some((order, _)) = order {
                    tempo::sort(&c, &app, id, *order);
                }
            }
            Target::Access(uri) => sharing::chosen(&c, &app, &uri, &action),
            Target::Jam(link) if action == "join" => jam::join_now(&c, &app, link),
            Target::Transition(from, to) => mix::chosen(&app, &from, &to, &action),
            Target::Drama(artist, on) if action == "all" => drama::set_artist(&app, &artist, on),
            Target::Episode(entry) if action == "play" => drama::play_episode(&c, &app, &entry),
            Target::Jam(_) | Target::Drama(..) | Target::Episode(_) => {}
            Target::Add(songs) => for_playlist(&c, &app, songs, &action),
        }
    });
}

/// Before the device that is to download something.
const AWAY: &str = "away:";

const IN_TIME: &str = "Play in time with other devices (beta)";

#[derive(Default)]
pub struct Menu(Vec<Action>);

impl Menu {
    /// Other devices that can download this.
    fn add_away(&mut self, icons: &Icons, uri: &str) {
        if !cloud::orders::can_send(uri) {
            return;
        }
        for computer in cloud::orders::computers().into_iter().take(3) {
            let text = format!("Download on {}", computer.name);
            self.add(
                &format!("{AWAY}{}", computer.id),
                icons.get_computer(),
                &text,
            );
        }
    }

    pub fn add(&mut self, id: &str, icon: slint::Image, text: &str) {
        self.0.push(Action {
            active: false,
            danger: false,
            id: id.into(),
            icon,
            text: text.into(),
        });
    }

    /// Whether the one that was added last is what counts now.
    pub fn mark_last(&mut self, active: bool) {
        if let Some(action) = self.0.last_mut() {
            action.active = active;
        }
    }

    /// Pinning a list and whether it counts for the taste of the user.
    fn add_marks(&mut self, icons: &Icons, uri: &str) {
        match marks::is(Mark::Pinned, uri) {
            true => self.add("unpin", icons.get_pin(), "Unpin"),
            false => self.add("pin", icons.get_pin(), "Pin to the top"),
        }
        if Kind::of(uri) == Some(Kind::Playlist) && uri != LIKED_SONGS {
            match marks::is(Mark::Ignored, uri) {
                true => self.add("count", icons.get_artist(), "Let it count for your taste"),
                false => self.add("ignore", icons.get_block(), "Leave out of your taste"),
            }
        }
    }

    pub fn show(self, app: &App, target: Target) {
        TARGET.set(target);
        let sheet = app.global::<Sheet>();
        sheet.set_actions(ModelRc::new(VecModel::from(self.0)));
        sheet.set_volume(
            match TARGET.with_borrow(|t| matches!(t, Target::Devices(_))) {
                true => playback::device_volume().unwrap_or(-1.0),
                false => -1.0,
            },
        );
        sheet.set_open(true);
    }
}

fn track_menu(app: &App, id: i32) {
    let Some(track) = library::track(id) else {
        return;
    };
    let Some(item) = library::item(&track.uri) else {
        return;
    };
    let sheet = app.global::<Sheet>();
    sheet.set_cover(track.cover);
    sheet.set_title(track.title);
    sheet.set_subtitle(track.artist);
    song_menu(app, Some(id), item);
}

/// The menu of the big player.
pub fn playing_menu(app: &App, item: Item) {
    let sheet = app.global::<Sheet>();
    sheet.set_cover(app.global::<crate::Playback>().get_cover());
    sheet.set_title(item.title.as_str().into());
    sheet.set_subtitle(item.artist.as_str().into());
    song_menu(app, None, item);
}

fn artists_of(uri: &str) -> Vec<Link> {
    library::links(uri).map_or_else(Vec::new, |links| links.artists)
}

/// The own playlist that this song was mixed into.
fn suggested_for(item: &Item) -> Option<Entry> {
    let list = item.suggested.then(playback::context_uri)??;
    let mut own = account::own_playlists().into_iter();
    own.find(|own| own.uri == list)
}

fn song_menu(app: &App, row: Option<i32>, item: Item) {
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    let song = Kind::of(&item.uri) == Some(Kind::Track);
    if song {
        if account::is_saved(&item.uri) {
            menu.add("unlike", icons.get_added(), "Remove from Liked Songs");
        } else {
            menu.add("like", icons.get_add(), "Add to Liked Songs");
        }
        menu.add("list", icons.get_add_to_list(), "Add to playlist");
        if let Some(list) = suggested_for(&item) {
            menu.add("take", icons.get_plus(), &format!("Add to {}", list.title));
        }
    }
    if let Some(track) = row.and_then(library::track) {
        if open_editable(app, row) {
            menu.add("drop", icons.get_minus(), "Remove from this playlist");
        }
        match track.state {
            TrackState::Done | TrackState::Waiting | TrackState::Active => {}
            TrackState::Failed | TrackState::Cancelled => {
                menu.add("download", icons.get_retry(), "Download again");
            }
            TrackState::Idle => {
                let text = match track.size.as_str() {
                    "" => "Download".to_string(),
                    size => format!("Download ({size})"),
                };
                menu.add("download", icons.get_download(), &text);
            }
        }
        menu.add_away(&icons, &item.uri);
    } else {
        let text = match app.global::<crate::Visualizer>().get_on() {
            true => "Turn off visualizer",
            false => "Visualizer",
        };
        menu.add("visualizer", icons.get_quality(), text);
        menu.add("sleep", icons.get_timer(), "Sleep timer");
    }
    if song {
        if wishes::is_blocked(&item.uri) {
            menu.add("allow", icons.get_block(), "Play this again");
        } else {
            menu.add("block", icons.get_block(), "Never play this");
        }
    }
    if row.is_some() {
        menu.add("queue", icons.get_queue(), "Add to queue");
    }
    if song {
        menu.add("radio", icons.get_radio(), "Go to song radio");
    }
    if library::links(&item.uri).is_some_and(|links| links.album.is_some()) {
        menu.add("album", icons.get_album(), "Go to album");
    }
    for artist in artists_of(&item.uri).into_iter().take(4) {
        let text = format!("Go to {}", artist.name);
        menu.add(&artist.uri, icons.get_artist(), &text);
    }
    if song {
        menu.add("credits", icons.get_people(), "Credits");
    }
    menu.add("keep-cover", icons.get_picture(), "Save cover as picture");
    menu.add("share", icons.get_share(), "Share");
    menu.show(app, Target::Track(row, item));
}

/// The row is in the opened list, and the user may change that.
/// Saved lists of older versions do not say, but the account knows its own.
fn may_edit(list: &Collection) -> bool {
    let own = || {
        account::own_playlists()
            .iter()
            .any(|own| list.uri == own.uri)
    };
    list.editable || own()
}

fn open_editable(app: &App, row: Option<i32>) -> bool {
    let list = row.and_then(library::owner_of).and_then(library::find);
    list.is_some_and(|list| list.id == app.get_open().id && may_edit(&list))
}

fn send_away(c: &Rc<Controller>, app: &App, target: &Target, device: &str) {
    let (uri, title) = match target {
        Target::Track(_, item) => (item.uri.clone(), item.title.clone()),
        Target::Entry(entry) => (entry.uri.clone(), entry.title.clone()),
        Target::Collection(id) => match library::find(*id) {
            Some(list) => (list.uri.into(), list.title.into()),
            None => return,
        },
        _ => return,
    };
    cloud::orders::send(c, app, device, &uri, &title);
}

pub fn enqueue(app: &App, items: Vec<Item>) {
    playback::send(Command::Enqueue(items));
    app.set_notice("Added to queue".into());
    crate::look::play(crate::Feel::Done);
}

fn for_track(c: &Rc<Controller>, app: &App, row: Option<i32>, item: &Item, action: &str) {
    match action {
        "download" => {
            if let Some(id) = row {
                c.download_track(app, id);
            }
        }
        "queue" => enqueue(app, vec![item.clone()]),
        "like" | "unlike" => {
            account::set_saved(c, app, &playback::as_entry(item), action == "like");
            playback::show_liked(app);
        }
        "list" => playlist_menu(app, vec![item.uri.clone()]),
        "take" => {
            if let Some(list) = suggested_for(item) {
                pages::add_to_playlist(c, app, &list.uri, &list.title, vec![item.uri.clone()]);
            }
        }
        "drop" => {
            let list = row.and_then(library::owner_of);
            if let Some(list) = list {
                if let Some((row, uri)) = row.and_then(|row| library::remove_track(app, row)) {
                    pages::edit_playlist(c, list, Edit::Remove(row, uri));
                }
            }
        }
        "visualizer" => crate::visualizer::toggle(c, app),
        "sleep" => sleep_menu(app),
        "block" | "allow" => {
            let name = format!("{} – {}", item.title, item.artist);
            wishes::set_blocked(app, &item.uri, &name, action == "block");
            if action == "block" {
                playback::leave_out(app);
            }
        }
        "radio" => {
            let (uri, title) = (item.uri.clone(), format!("{} Radio", item.title));
            app.set_notice("Looking for similar songs…".into());
            c.worker.ask(
                move |source| async move { source.radio(&uri).await },
                move |app, answer| match answer {
                    Ok(list) => {
                        app.set_notice(Default::default());
                        app.global::<crate::Client>().invoke_open(crate::Entry {
                            uri: list.into(),
                            title: title.into(),
                            ..Default::default()
                        });
                    }
                    Err(e) => {
                        app.set_notice(Default::default());
                        app.set_message(e.into());
                    }
                },
            );
        }
        "album" => {
            if let Some(album) = library::links(&item.uri).and_then(|links| links.album) {
                pages::open_uri(c, app, &album.uri, &album.name);
            }
        }
        "share" => pages::share(app, &item.uri),
        "keep-cover" => {
            let name = format!("{} - {}", item.artist, item.title);
            artwork::keep(c, app, item.cover_url.clone(), &name);
        }
        "credits" => {
            let title = format!("{} • {}", item.title, item.artist);
            pages::open_uri(c, app, &boards::credits_of(&item.uri), &title);
        }
        artist => pages::open_uri(c, app, artist, ""),
    }
}

/// Lets the user pick one of their playlists.
fn playlist_menu(app: &App, songs: Vec<String>) {
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    menu.add("", icons.get_plus(), "New playlist");
    for list in account::own_playlists() {
        menu.add(&list.uri, icons.get_list(), &list.title);
    }
    let sheet = app.global::<Sheet>();
    sheet.set_cover(Default::default());
    sheet.set_title("Add to playlist".into());
    sheet.set_subtitle(if songs.len() == 1 {
        "1 song".into()
    } else {
        format!("{} songs", songs.len()).into()
    });
    menu.show(app, Target::Add(songs));
}

fn for_playlist(c: &Rc<Controller>, app: &App, songs: Vec<String>, list: &str) {
    if list.is_empty() {
        pages::create_playlist(c, app, songs);
        return;
    }
    let mut own = account::own_playlists().into_iter();
    if let Some(own) = own.find(|own| own.uri == list) {
        pages::add_to_playlist(c, app, list, &own.title, songs);
    }
}

/// The menu of a folder of playlists.
pub fn folder_menu(app: &App, uri: &str) {
    let folders = account::folders();
    let Some(folder) = folders.get(uri) else {
        return;
    };
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    menu.add("fill", icons.get_add_to_list(), "Add playlists");
    menu.add("rename", icons.get_edit(), "Rename");
    menu.add(
        "delete",
        icons.get_remove(),
        "Delete folder, keep playlists",
    );
    let sheet = app.global::<Sheet>();
    sheet.set_cover(Default::default());
    sheet.set_title(folder.name.as_str().into());
    sheet.set_subtitle("Folder".into());
    menu.show(app, Target::Folder(folder.clone()));
}

fn for_folder(c: &Rc<Controller>, app: &App, folder: &Folder, action: &str) {
    match action {
        "fill" => fill_menu(app, &folder.uri),
        "rename" => {
            let (c, uri) = (c.clone(), folder.uri.clone());
            pages::ask_name(
                app,
                "Rename folder",
                "Save",
                &folder.name,
                move |app, name| {
                    let uri = uri.clone();
                    account::edit_folders(&c, app, FolderEdit::Rename(Folder { uri, name }));
                },
            );
        }
        "delete" => {
            account::edit_folders(c, app, FolderEdit::Delete(folder.uri.clone()));
            pages::leave_folder(c, app, &folder.uri);
        }
        _ => {}
    }
}

/// Lets the user pick playlists that are not in the folder yet.
fn fill_menu(app: &App, folder: &str) {
    let icons = app.global::<Icons>();
    let folders = account::folders();
    let mut menu = Menu(Vec::new());
    for list in account::read(|library| library.entries.clone()) {
        if list.kind == Kind::Playlist && folders.folder_of(&list.uri) != Some(folder) {
            menu.add(&list.uri, icons.get_list(), &list.title);
        }
    }
    let name = folders.get(folder).map_or("", |folder| &folder.name);
    let sheet = app.global::<Sheet>();
    sheet.set_cover(Default::default());
    sheet.set_title(format!("Add to {name}").into());
    sheet.set_subtitle(if menu.0.is_empty() {
        "All playlists are in it".into()
    } else {
        "Tap all that belong there".into()
    });
    menu.show(app, Target::Fill(folder.into()));
}

/// Lets the user pick a folder for a playlist.
fn stow_menu(app: &App, uri: &str, title: &str) {
    let icons = app.global::<Icons>();
    let folders = account::folders();
    let current = folders.folder_of(uri);
    let mut menu = Menu(Vec::new());
    menu.add("new", icons.get_plus(), "New folder");
    if current.is_some() {
        menu.add("out", icons.get_minus(), "Take out of the folder");
    }
    for folder in &folders.all {
        menu.add(&folder.uri, icons.get_folder(), &folder.name);
        if let Some(action) = menu.0.last_mut() {
            action.active = current == Some(&folder.uri);
        }
    }
    let sheet = app.global::<Sheet>();
    sheet.set_cover(Default::default());
    sheet.set_title(title.into());
    sheet.set_subtitle("Move to a folder".into());
    menu.show(app, Target::Stow(uri.into()));
}

fn stow(c: &Rc<Controller>, app: &App, playlist: String, action: &str) {
    let folder = match action {
        "new" => return pages::create_folder(c, app, Some(playlist)),
        "out" => None,
        folder => Some(folder.to_string()),
    };
    let folders = account::folders();
    app.set_notice(match folder.as_ref().and_then(|uri| folders.get(uri)) {
        Some(folder) => format!("Moved to {}", folder.name).into(),
        None => "Taken out of the folder".into(),
    });
    crate::look::play(crate::Feel::Done);
    account::edit_folders(c, app, FolderEdit::Put { playlist, folder });
}

/// Playlists of the account can go into folders.
fn may_stow(uri: &str) -> bool {
    uri != LIKED_SONGS && Kind::of(uri) == Some(Kind::Playlist) && account::is_saved(uri)
}

pub fn sleep_menu(app: &App) {
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    for minutes in [5, 10, 15, 30, 45, 60] {
        let text = format!("{minutes} minutes");
        menu.add(&minutes.to_string(), icons.get_timer(), &text);
    }
    if playback::tells_story() {
        menu.add("episode", icons.get_timer(), "End of episode");
    } else {
        menu.add("0", icons.get_timer(), "End of track");
    }
    if !app.global::<crate::Playback>().get_sleep().is_empty() {
        menu.add("off", icons.get_close(), "Turn off");
    }
    let sheet = app.global::<Sheet>();
    sheet.set_cover(app.global::<crate::Playback>().get_cover());
    sheet.set_title("Sleep timer".into());
    sheet.set_subtitle("Stop the music in".into());
    menu.show(app, Target::Sleep);
}

pub fn device_menu(app: &App, devices: Vec<Device>) {
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    for device in &devices {
        let icon = match device.kind {
            connect::Kind::Computer => icons.get_computer(),
            connect::Kind::Phone => icons.get_phone(),
            connect::Kind::Tv => icons.get_tv(),
            connect::Kind::Speaker => icons.get_speaker(),
        };
        let name = if device.this {
            platform::THIS_DEVICE
        } else {
            &device.name
        };
        menu.add(&device.id, icon, name);
        if let Some(action) = menu.0.last_mut() {
            action.active = device.active;
        }
    }
    let sheet = app.global::<Sheet>();
    sheet.set_cover(app.global::<crate::Playback>().get_cover());
    sheet.set_title("Connect".into());
    sheet.set_subtitle(match devices.len() {
        0 | 1 => "Open Spotify on another device to see it here".into(),
        _ => "Where the music plays".into(),
    });
    menu.add("jam", icons.get_people(), "Jam");
    menu.add(together::HOST, icons.get_speaker(), IN_TIME);
    menu.show(app, Target::Devices(devices));
}

/// Several devices that play the same at the same moment.
pub fn together_menu(app: &App, contents: together::Menu) {
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    for (id, text) in &contents.choices {
        let icon = match id.as_str() {
            "host" => icons.get_radio(),
            "stop" | "leave" => icons.get_close(),
            "type" => icons.get_edit(),
            "late" | "early" => icons.get_timer(),
            _ => icons.get_speaker(),
        };
        menu.add(id, icon, text);
    }
    let sheet = app.global::<Sheet>();
    sheet.set_cover(app.global::<crate::Playback>().get_cover());
    sheet.set_title("In time (beta)".into());
    sheet.set_subtitle(contents.about.into());
    menu.show(app, Target::Together);
}

pub fn shows_together() -> bool {
    TARGET.with_borrow(|target| matches!(target, Target::Together))
}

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

fn for_anything(app: &App, entry: Entry) {
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    if entry.kind == Kind::Profile {
        if let Some(activity) = boards::activity_of(&entry.uri) {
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

fn for_entry(c: &Rc<Controller>, app: &App, entry: &Entry, action: &str) {
    if for_list(c, app, &entry.uri, &entry.title, action) {
        return;
    }
    match action {
        "friend-song" | "friend-list" => {
            let Some(activity) = boards::activity_of(&entry.uri) else {
                return;
            };
            if action == "friend-song" {
                pages::play_address(c, app, &activity.track, &activity.title);
            } else {
                pages::open_uri(c, app, &activity.context, &activity.context_name);
            }
        }
        "save" | "unsave" => account::set_saved(c, app, entry, action == "save"),
        "delete" => account::set_saved(c, app, entry, false),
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
fn for_list(c: &Rc<Controller>, app: &App, uri: &str, title: &str, action: &str) -> bool {
    match action {
        "pin" | "unpin" => marks::set(c, app, Mark::Pinned, uri, action == "pin"),
        "ignore" | "count" => marks::set(c, app, Mark::Ignored, uri, action == "ignore"),
        "invite" => sharing::invite(c, app, uri),
        "access" => sharing::open(c, app, uri, title),
        _ => return false,
    }
    true
}

fn rename(c: &Rc<Controller>, app: &App, uri: &str, title: &str) {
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

pub fn sort_menu(app: &App, id: i32) {
    let Some(list) = library::find(id) else {
        return;
    };
    let icons = app.global::<Icons>();
    let current = tempo::order_of(&list.uri);
    let mut menu = Menu(Vec::new());
    for (order, name) in Order::ALL {
        menu.add(name, icons.get_grip(), name);
        if let Some(action) = menu.0.last_mut() {
            action.active = order == current;
        }
    }
    let sheet = app.global::<Sheet>();
    sheet.set_cover(list.cover);
    sheet.set_title(list.title);
    sheet.set_subtitle("Sort by".into());
    menu.show(app, Target::Sort(id));
}

/// Days that everything can go back to, like 2027-01-31.
pub fn day_menu(app: &App, days: &[String]) {
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    for day in days {
        menu.add(day, icons.get_history(), &cloud::day_name(day));
    }
    let sheet = app.global::<Sheet>();
    sheet.set_cover(icons.get_logo());
    sheet.set_title("Restore an earlier day".into());
    sheet.set_subtitle("As it was in the morning".into());
    menu.show(app, Target::Day);
}

/// Asks twice. `sure` if it was agreed to once.
pub fn delete_menu(app: &App, sure: bool) {
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    let (title, text) = match sure {
        false => ("Delete account?", "Delete account"),
        true => ("Really delete it?", "Delete for good"),
    };
    menu.add("yes", icons.get_remove(), text);
    if let Some(action) = menu.0.last_mut() {
        action.danger = true;
    }
    menu.add("no", icons.get_close(), "Cancel");
    let sheet = app.global::<Sheet>();
    sheet.set_cover(icons.get_logo());
    sheet.set_title(title.into());
    sheet.set_subtitle("What is on this device stays".into());
    menu.show(app, Target::DeleteAccount(sure));
}

/// Asks before anything goes.
fn tidy_menu(app: &App, id: i32) {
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

fn collection_menu(app: &App, id: i32) {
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
    if !collection.done && opened {
        menu.add("select", icons.get_select(), "Select songs to download");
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

fn for_collection(c: &Rc<Controller>, app: &App, id: i32, action: &str) {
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
                account::set_saved(c, app, &entry, false);
                app.global::<crate::Client>().invoke_back();
                library::remove(app, id);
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
            if app.get_page() == crate::Page::Collection && app.get_open().id == id {
                app.global::<crate::Client>().invoke_back();
            }
            library::remove(app, id);
        }
        _ => {}
    }
}
