//! The menus of tracks and lists.

use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, VecModel};
use spotiplayer_core::browse::{Edit, Entry, Kind, Link};
use spotiplayer_core::connect::{self, Device};
use spotiplayer_core::folders::{Folder, FolderEdit};
use spotiplayer_core::local::is_local;
use spotiplayer_core::notes::can_share;
use spotiplayer_core::uri::LIKED_SONGS;
use spotiplayer_player::{Command, Item};

use crate::marks::Mark;
use crate::tempo::Order;
use crate::{
    account, artwork, boards, cloud, covers, drama, jam, library, marks, mix, notes, pages, people,
    platform, playback, sharing, social, tempo, together, wishes, Action, App, Collection,
    Controller, Icons, Sheet, TrackState,
};

mod entries;
mod lists;

pub use entries::*;
pub use lists::*;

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
    /// An own playlist that goes, once the user agrees. With its number if it
    /// is kept in the app.
    DeletePlaylist(Entry, Option<i32>),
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
            Target::DeletePlaylist(entry, id) if action == "yes" => {
                delete_playlist(&c, &app, &entry, id)
            }
            Target::DeletePlaylist(..) => {}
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

const IN_TIME: &str = "Play in time (beta)";

/// What cannot be done with YouTube Music.
const ONLY_SPOTIFY: [&str; 15] = [
    "radio",
    "friends",
    "note",
    "send",
    "moment",
    "day-song",
    "credits",
    "invite",
    "access",
    "pin",
    "ignore",
    "format",
    "quality",
    "jam",
    together::HOST,
];

/// The place of an action in a long menu.
fn group_of(id: &str) -> u8 {
    match id {
        "like" | "unlike" | "save" | "unsave" | "list" | "take" | "friend-song" | "friend-list" => {
            0
        }
        "next" | "queue" | "radio" | "friends" | "share" | "message" | "profile" | "send"
        | "moment" | "note" | "day-song" => 1,
        "find" | "sort" | "select" | "visualizer" | "effects" | "sleep" => 2,
        "album" | "credits" => 3,
        "download" | "all" | "follow" | "format" | "quality" | "folder" | "keep-cover" => 4,
        "pin" | "unpin" | "ignore" | "count" | "drama" | "stow" | "edit" | "invite" | "access"
        | "rename" | "cover" | "tidy" => 5,
        "block" | "allow" | "drop" | "remove" | "delete" => 6,
        id if id.starts_with(AWAY) => 4,
        // Artists have their address here.
        _ => 3,
    }
}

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
            off: false,
            apart: false,
            id: id.into(),
            icon,
            text: text.into(),
        });
    }

    /// Only the host decides on the order in a Jam.
    fn add_next(&mut self, icons: &Icons) {
        if !jam::is_guest() {
            self.add("next", icons.get_play_next(), "Play next");
        }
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
                true => self.add("count", icons.get_artist(), "Count for your taste"),
                false => self.add("ignore", icons.get_block(), "Leave out of your taste"),
            }
        }
    }

    /// Puts what belongs together below each other, with a line in between.
    fn group(&mut self) {
        self.0.sort_by_key(|action| group_of(&action.id));
        let groups: Vec<u8> = self.0.iter().map(|a| group_of(&a.id)).collect();
        for (action, pair) in self.0.iter_mut().skip(1).zip(groups.windows(2)) {
            action.apart = pair[0] != pair[1];
        }
    }

    pub fn show(mut self, app: &App, target: Target) {
        if app.global::<crate::YouTube>().get_alone() {
            for action in &mut self.0 {
                action.off = ONLY_SPOTIFY.contains(&action.id.as_str());
            }
        }
        if matches!(
            target,
            Target::Track(..) | Target::Collection(_) | Target::Entry(_)
        ) {
            self.group();
        }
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
            _ if track.local => {}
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
        let visualizer = app.global::<crate::Visualizer>();
        let text = match visualizer.get_on() {
            true => "Turn off visualizer",
            false => "Visualizer",
        };
        menu.add("visualizer", icons.get_quality(), text);
        if visualizer.get_on() {
            let other = match visualizer.get_style() {
                0 => "MilkDrop effects",
                _ => "Modern effects",
            };
            menu.add("effects", icons.get_quality(), other);
        }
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
        menu.add_next(&icons);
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
        menu.add("credits", icons.get_info(), "Credits");
    }
    if can_share(&item.uri) {
        menu.add("friends", icons.get_message(), "Share with friends");
    }
    if !is_local(&item.uri) {
        menu.add("keep-cover", icons.get_picture(), "Save cover as picture");
        menu.add("share", icons.get_share(), "Share");
    }
    menu.show(app, Target::Track(row, item));
}

/// What friends can get of this song.
fn friends_menu(app: &App, row: Option<i32>, item: Item) {
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    menu.add("send", icons.get_message(), "Send to a friend");
    if playing_now(&item) {
        menu.add("moment", icons.get_timer(), "Comment on this moment");
    }
    menu.add("note", icons.get_note(), "Share as a note");
    menu.add("day-song", icons.get_auto(), "Song of the day");
    menu.show(app, Target::Track(row, item));
}

fn playing_now(item: &Item) -> bool {
    playback::current().is_some_and(|now| now.uri == item.uri)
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

/// Puts these before everything else that comes.
pub fn enqueue_next(app: &App, items: Vec<Item>) {
    playback::send(Command::EnqueueNext(items));
    app.set_notice("Playing next".into());
    crate::look::play(crate::Feel::Done);
}

fn for_track(c: &Rc<Controller>, app: &App, row: Option<i32>, item: &Item, action: &str) {
    match action {
        "download" => {
            if let Some(id) = row {
                c.download_track(app, id);
            }
        }
        "next" => enqueue_next(app, vec![item.clone()]),
        "queue" => enqueue(app, vec![item.clone()]),
        "like" | "unlike" => {
            account::set_saved(c, app, &playback::as_entry(item), action == "like");
            playback::show_liked(app);
        }
        "list" => playlist_menu(app, vec![item.uri.clone()]),
        "note" => notes::write_with(app, item),
        "friends" => friends_menu(app, row, item.clone()),
        "send" => social::send_song(app, item, None),
        "moment" => social::send_song(app, item, Some(playback::position_ms())),
        "day-song" => social::share_day_song(c, app, notes::as_song(item)),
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
        "effects" => {
            let visualizer = app.global::<crate::Visualizer>();
            visualizer.invoke_set_style(1 - visualizer.get_style());
        }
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
    menu.add("delete", icons.get_remove(), "Delete folder");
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
    if playback::plays_elsewhere() {
        // It does not tell when a track ends.
    } else if playback::tells_story() {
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
    sheet.set_subtitle(Default::default());
    menu.show(app, Target::Sleep);
}

/// `casts` are those in the network, which know nothing of Spotify.
pub fn device_menu(app: &App, devices: Vec<Device>, casts: Vec<playback::CastRow>) {
    let icons = app.global::<Icons>();
    let mut menu = Menu(Vec::new());
    for device in &devices {
        let icon = match device.kind {
            _ if device.this && platform::IS_PHONE => icons.get_phone(),
            _ if device.this => icons.get_computer(),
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
            action.active = device.active && !casts.iter().any(|cast| cast.active);
        }
    }
    for cast in &casts {
        let icon = match cast.screen {
            true => icons.get_tv(),
            false => icons.get_speaker(),
        };
        menu.add(&cast.id, icon, &cast.name);
        menu.mark_last(cast.active);
    }
    let sheet = app.global::<Sheet>();
    sheet.set_cover(Default::default());
    sheet.set_title("Connect".into());
    sheet.set_subtitle(Default::default());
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

pub fn shows_devices() -> bool {
    TARGET.with_borrow(|target| matches!(target, Target::Devices(_)))
}

pub fn shows_together() -> bool {
    TARGET.with_borrow(|target| matches!(target, Target::Together))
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
    sheet.set_subtitle(Default::default());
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
    sheet.set_subtitle(Default::default());
    menu.show(app, Target::DeleteAccount(sure));
}
