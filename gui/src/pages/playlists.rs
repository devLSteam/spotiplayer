//! Creates and changes playlists and folders.

use std::rc::Rc;

use slint::ComponentHandle;
use spotiplayer_core::browse::Edit;
use spotiplayer_core::folders::{Folder, FolderEdit};

use super::saved::library_changed;
use crate::{account, library, App, Client, Controller, Prompt};

// Playlists.

/// Asks for a name and does something with it.
pub fn ask_name(
    app: &App,
    title: &str,
    action: &str,
    text: &str,
    done: impl Fn(&App, String) + 'static,
) {
    ask_text(app, title, action, "Name", done);
    app.global::<Prompt>().set_text(text.into());
}

/// `hint` is shown while nothing is written.
pub fn ask_text(
    app: &App,
    title: &str,
    action: &str,
    hint: &str,
    done: impl Fn(&App, String) + 'static,
) {
    let prompt = app.global::<Prompt>();
    prompt.set_title(title.into());
    prompt.set_action(action.into());
    prompt.set_placeholder(hint.into());
    prompt.set_text(Default::default());
    let weak = app.as_weak();
    prompt.on_done(move |text| {
        let text = text.trim();
        if let Some(app) = weak.upgrade().filter(|_| !text.is_empty()) {
            done(&app, text.to_string());
        }
    });
    prompt.set_open(true);
}

/// Creates a folder, maybe with a playlist in it.
pub fn create_folder(c: &Rc<Controller>, app: &App, with: Option<String>) {
    let c = c.clone();
    ask_name(app, "New folder", "Create", "", move |app, name| {
        let folder = Folder::new(&name);
        app.set_notice(format!("Created {name}").into());
        crate::look::play(crate::Feel::Done);
        let with = with.clone();
        account::edit_folders(&c, app, FolderEdit::Create { folder, with });
    });
}

/// Creates a playlist, maybe with songs.
pub fn create_playlist(c: &Rc<Controller>, app: &App, songs: Vec<String>) {
    let c = c.clone();
    let title = if songs.is_empty() {
        "Give your playlist a name"
    } else {
        "New playlist"
    };
    ask_name(app, title, "Create", "My playlist", move |app, name| {
        let (title, songs) = (name.clone(), songs.clone());
        let open = songs.is_empty();
        app.set_notice(format!("Creating {name}…").into());
        c.worker.ask(
            move |source| async move {
                let uri = source.create_playlist(&name).await?;
                if !songs.is_empty() {
                    source.edit_playlist(&uri, &Edit::Add(songs)).await?;
                }
                Ok(uri)
            },
            move |app, answer| match answer {
                Ok(uri) => {
                    account::put_playlist(&uri, &title);
                    app.set_notice(format!("Created {title}").into());
                    crate::look::play(crate::Feel::Done);
                    library_changed(app);
                    if open {
                        let entry = crate::Entry {
                            uri: uri.into(),
                            title: title.into(),
                            ..Default::default()
                        };
                        app.global::<Client>().invoke_open(entry);
                    }
                }
                Err(e) => {
                    app.set_notice(Default::default());
                    app.set_message(e.into());
                }
            },
        );
    });
}

pub fn add_to_playlist(c: &Rc<Controller>, app: &App, list: &str, title: &str, songs: Vec<String>) {
    let (uri, title) = (list.to_string(), title.to_string());
    app.set_notice(format!("Added to {title}").into());
    crate::look::play(crate::Feel::Done);
    let edited = uri.clone();
    let shared = c.worker.handle();
    c.worker.ask(
        move |source| async move { source.edit_playlist(&edited, &Edit::Add(songs)).await },
        move |app, answer| match answer {
            // What is shown of it is not up to date any more.
            Ok(()) => library::outdated(app, &uri, |id| shared.update_quietly(id, uri.clone())),
            Err(e) => {
                app.set_notice(Default::default());
                app.set_message(e.into());
            }
        },
    );
}

/// Changes the songs of a playlist. What is shown has changed already.
pub fn edit_playlist(c: &Rc<Controller>, id: i32, edit: Edit) {
    let Some(uri) = library::find(id).map(|list| list.uri.to_string()) else {
        return;
    };
    let shared = c.worker.handle();
    c.worker.ask(
        move |source| async move { source.edit_playlist(&uri, &edit).await },
        move |app, answer| {
            if let Err(e) = answer {
                app.set_message(e.into());
                if let Some(list) = library::find(id) {
                    shared.update_quietly(id, list.uri.to_string());
                }
            }
        },
    );
}

/// Takes songs out of a playlist that are in it more than once.
pub fn tidy(c: &Rc<Controller>, app: &App, id: i32) {
    let Some(list) = library::find(id) else {
        return;
    };
    let (uri, shared) = (list.uri.to_string(), c.worker.handle());
    app.set_notice("Removing duplicates…".into());
    let asked = uri.clone();
    c.worker.ask(
        move |source| async move { source.edit_playlist(&asked, &Edit::Tidy).await },
        move |app, answer| match answer {
            Ok(()) => {
                library::drop_doubles(app, id);
                app.set_notice("Every song is there only once now".into());
                shared.update_quietly(id, uri);
            }
            Err(e) => app.set_message(e.into()),
        },
    );
}
