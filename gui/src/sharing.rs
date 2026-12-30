//! Playlists with others: who may see and change them, invitations, Blend.
//! UI thread only.

use slint::ComponentHandle;
use spotiplayer_core::people::{is_blend, Blend};
use spotiplayer_core::sharing::{is_invitation, Access};

use crate::menu::{Menu, Target};
use crate::source::{Request, Source};
use crate::{account, pages, platform, App, Controller, Icons, Sheet};

const CHOICES: [(Access, &str, &str); 3] = [
    (Access::Private, "private", "Only you and those you invited"),
    (
        Access::Listen,
        "listen",
        "Everybody with the link can listen",
    ),
    (
        Access::Change,
        "change",
        "Everybody with the link can add songs",
    ),
];

/// Asks for something, with a note as long as that takes.
fn request<T: Send + 'static, F: Request<T>>(
    c: &Controller,
    app: &App,
    note: &str,
    request: impl FnOnce(Source) -> F + Send + 'static,
    done: impl FnOnce(&App, T) + Send + 'static,
) {
    app.set_notice(note.into());
    c.worker.ask(request, move |app, answer| {
        app.set_notice(Default::default());
        match answer {
            Ok(answer) => done(app, answer),
            Err(e) => app.set_message(e.into()),
        }
    });
}

/// Offers who may do what with an own playlist.
pub fn open(c: &Controller, app: &App, uri: &str, title: &str) {
    let (asked, uri, title) = (uri.to_string(), uri.to_string(), title.to_string());
    request(
        c,
        app,
        "Asking who may see it…",
        move |source| async move { source.access(&asked).await },
        move |app, access| access_menu(app, &uri, &title, access),
    );
}

fn access_menu(app: &App, uri: &str, title: &str, current: Access) {
    let icons = app.global::<Icons>();
    let mut menu = Menu::default();
    for (access, id, text) in CHOICES {
        let icon = match access {
            Access::Private => icons.get_lock(),
            Access::Listen => icons.get_people(),
            Access::Change => icons.get_edit(),
        };
        menu.add(id, icon, text);
        menu.mark_last(access == current);
    }
    menu.add("show", icons.get_artist(), "Show on your profile");
    menu.add("hide", icons.get_block(), "Leave out of your profile");
    let sheet = app.global::<Sheet>();
    sheet.set_cover(Default::default());
    sheet.set_title(title.into());
    sheet.set_subtitle("Who can see this playlist".into());
    menu.show(app, Target::Access(uri.into()));
}

pub fn chosen(c: &Controller, app: &App, uri: &str, action: &str) {
    let uri = uri.to_string();
    let public = action == "show";
    if public || action == "hide" {
        let text = match public {
            true => "On your profile now",
            false => "Not on your profile any more",
        };
        request(
            c,
            app,
            "",
            move |source| async move { source.set_on_profile(&uri, public).await },
            move |app, ()| app.set_notice(text.into()),
        );
        return;
    }
    let Some((access, _, text)) = CHOICES.into_iter().find(|(_, id, _)| *id == action) else {
        return;
    };
    request(
        c,
        app,
        "",
        move |source| async move { source.set_access(&uri, access).await },
        move |app, ()| app.set_notice(text.into()),
    );
}

const INVITING: &str = "Creating an invitation…";

/// Hands a link to the system, or shows it.
pub fn pass_on(app: &App, link: String) {
    app.set_notice(if platform::share(&link) {
        platform::SHARED_NOTICE.into()
    } else {
        link.into()
    });
}

/// Shares a link with which others can change this playlist.
pub fn invite(c: &Controller, app: &App, uri: &str) {
    let uri = uri.to_string();
    let ask = move |source: Source| async move { source.invite(&uri).await };
    request(c, app, INVITING, ask, pass_on);
}

fn ask_to_log_in(app: &App) {
    // Somebody without Spotify only does that in the settings.
    match app.global::<crate::YouTube>().get_alone() {
        true => app.set_message("Log in to Spotify for this".into()),
        false => app.invoke_login(),
    }
}

/// Shares a link to a new Blend.
pub fn blend(c: &Controller, app: &App) {
    if !app.get_signed_in() {
        ask_to_log_in(app);
        return;
    }
    let ask = |source: Source| async move { source.invite_to_blend().await };
    request(c, app, INVITING, ask, pass_on);
}

/// Whether the text has an invitation, which is then accepted.
pub fn invited(c: &Controller, app: &App, text: &str) -> bool {
    let mut words = text.split_whitespace();
    let known = |word: &&str| is_blend(word) || is_invitation(word);
    let Some(link) = words.find(known).map(str::to_string) else {
        return false;
    };
    if !app.get_signed_in() {
        ask_to_log_in(app);
        return true;
    }
    request(
        c,
        app,
        "Accepting the invitation…",
        move |source| async move {
            if !is_blend(&link) {
                return source.accept_invitation(&link).await;
            }
            match source.blend(&link).await? {
                Blend::Ready(list) => Ok(list),
                Blend::Open { id, .. } => source.join_blend(&id).await,
            }
        },
        |app, uri| {
            crate::look::play(crate::Feel::Done);
            crate::playback::with_controller(|c| {
                pages::open_uri(c, app, &uri, "");
                // The new list is in the account now.
                account::sync(c, app, true);
            });
        },
    );
    true
}
