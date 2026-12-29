//! Guests vote in their browser on what plays next, see
//! [`spotiplayer_core::party`]. What they want goes to the player here.

use std::cell::RefCell;
use std::net::IpAddr;
use std::rc::Rc;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use slint::ComponentHandle;
use spotiplayer_core::browse::Found;
use spotiplayer_core::party::{Party, PartyEvent, Search, Song, Stage, COMING};
use spotiplayer_player::{together, Command, Item, Status};

use crate::connect::to_item;
use crate::worker::Handle;
use crate::{demo, jam, playback, sharing, App, Client, Controller, JamPage, JamState};

/// How long a guest waits for songs.
const PATIENCE: Duration = Duration::from_secs(12);

thread_local! {
    static PARTY: RefCell<Option<Party>> = const { RefCell::new(None) };
}

pub fn connect(app: &App, c: &Rc<Controller>) {
    let state = app.global::<JamState>();
    on!(state.on_vote, c, |c, app| {
        if start(&c, &app) {
            app.global::<JamState>().set_page(JamPage::Vote);
        }
    });
    on!(state.on_end_vote, c, |_c, app| end(&app));
    on!(state.on_share_vote, c, |_c, app| {
        sharing::pass_on(&app, app.global::<JamState>().get_vote_link().into())
    });
    on!(state.on_toggle_suggest, c, |_c, app| {
        let state = app.global::<JamState>();
        let on = !state.get_guests_suggest();
        state.set_guests_suggest(on);
        with(|party| party.let_suggest(on));
    });
}

fn with<T>(act: impl FnOnce(&Party) -> T) -> Option<T> {
    PARTY.with_borrow(|party| party.as_ref().map(act))
}

/// Returns whether it runs.
fn start(c: &Rc<Controller>, app: &App) -> bool {
    if with(|_| ()).is_some() {
        return true;
    }
    let Some(IpAddr::V4(address)) = together::own_address() else {
        app.set_message("Connect to a Wi-Fi first".into());
        return false;
    };
    let worker = c.worker.handle();
    let host = app.global::<Client>().get_name();
    // Guests do not need to know more than the first name.
    let host = host.split_whitespace().next().unwrap_or_default();
    let heard = worker.clone();
    let event = Arc::new(move |event| heard.show(move |app| follow_event(app, event)));
    let party = match Party::start(host, search(worker), event) {
        Ok(party) => party,
        Err(e) => {
            app.set_message(format!("Cannot let guests vote: {e}").into());
            return false;
        }
    };
    let link = party.link(address);
    let state = app.global::<JamState>();
    state.set_vote_code(jam::code(&link).unwrap_or_default());
    state.set_vote_link(link.into());
    state.set_vote_guests(0);
    state.set_guests_suggest(true);
    state.set_voting(true);
    PARTY.set(Some(party));
    follow();
    true
}

pub fn end(app: &App) {
    PARTY.set(None);
    let state = app.global::<JamState>();
    state.set_voting(false);
    state.set_page(JamPage::Main);
}

fn search(worker: Handle) -> Search {
    Arc::new(move |words| {
        let songs = |found: Found| {
            let songs = found.tracks.into_iter();
            let songs = songs.map(|(job, details)| to_item(job.uri.to_uri(), Some(details)));
            songs.map(|item| as_song(&item)).collect()
        };
        if demo::active() {
            return Some(songs(demo::search(words)));
        }
        let (done, answer) = mpsc::channel();
        let words = words.to_string();
        worker.ask(
            move |source| async move { source.search(&words).await },
            move |_, found| {
                let _ = done.send(found);
            },
        );
        Some(songs(answer.recv_timeout(PATIENCE).ok()?.ok()?))
    })
}

fn as_song(item: &Item) -> Song {
    Song {
        uri: item.uri.clone(),
        title: item.title.clone(),
        artist: item.artist.clone(),
        cover: item.cover_url.clone(),
        duration_ms: item.duration_ms,
    }
}

fn follow_event(app: &App, event: PartyEvent) {
    match event {
        PartyEvent::Guests(count) => app.global::<JamState>().set_vote_guests(count as i32),
        PartyEvent::Voted => follow(),
        PartyEvent::Suggested(song, name) => {
            app.set_notice(match name.as_str() {
                "" => format!("A guest suggested {}", song.title).into(),
                name => format!("{name} suggested {}", song.title).into(),
            });
            playback::send(Command::Enqueue(vec![Item {
                uri: song.uri,
                title: song.title,
                artist: song.artist,
                cover_url: song.cover,
                duration_ms: song.duration_ms,
                ..Default::default()
            }]));
        }
    }
}

/// Shows guests what plays, and puts what comes next in the order they want.
pub fn follow() {
    if with(|_| ()).is_none() {
        return;
    }
    let Some((now, position_ms, next, queued)) = playback::stage() else {
        return;
    };
    let stage = Stage {
        now: now.item.as_ref().map(as_song),
        playing: now.status == Status::Playing,
        position_ms,
        duration_ms: now.item.as_ref().map_or(0, |item| item.duration_ms),
        next: next.iter().take(COMING).map(as_song).collect(),
    };
    let next: Vec<String> = next.into_iter().map(|item| item.uri).collect();
    let order = with(|party| {
        party.show(stage);
        party.order(&next, queued)
    });
    if let Some((next, queued)) = order.flatten() {
        let among = next.len();
        playback::send(Command::Arrange {
            next,
            queued,
            among,
        });
    }
}
