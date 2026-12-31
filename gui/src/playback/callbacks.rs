//! What the buttons of the player do.

use std::rc::Rc;
use std::time::Instant;

use slint::ComponentHandle;
use spotiplayer_core::browse::Kind;
use spotiplayer_player::{Command, Repeat};

use super::about::load_extras;
use super::lyrics::show_line;
use super::saved::save;
use super::shuffle::next_shuffle;
use super::sleep::show_sleep;
use super::{
    at, context_uri, current, duration_ms, go_in_story, is_playing, play_list, send, show_position,
    toggle_liked, whole, with, SAVE_INTERVAL,
};
use crate::{account, artwork, drama, library, pages, App, Controller, Playback};

const SPEEDS: [(f32, &str); 6] = [
    (1.0, "1×"),
    (1.2, "1.2×"),
    (1.5, "1.5×"),
    (2.0, "2×"),
    (0.5, "0.5×"),
    (0.8, "0.8×"),
];

pub(super) fn connect(app: &App, c: &Rc<Controller>) {
    connect_buttons(app, c);
    connect_time(app, c);
    connect_queue(app, c);
    connect_song(app, c);
}

/// Play, pause, skip and the like.
fn connect_buttons(app: &App, c: &Rc<Controller>) {
    let playback = app.global::<Playback>();
    playback.on_toggle(|| {
        // After the end of a drama, its beginning comes next and not its last part.
        match context_uri().filter(|_| !is_playing()) {
            Some(context) if drama::is_over(&context) && whole().is_some() => {
                drama::go_to(&context, 0);
            }
            _ => send(Command::Toggle),
        }
    });
    playback.on_next(|| send(Command::Next));
    playback.on_previous(|| send(Command::Previous));
    playback.on_back(|| send(Command::Back));
    playback.on_set_volume(|volume| {
        // The ear hears steps in the quiet part better.
        if let Some(engine) = with(|state| state.engine.clone()) {
            engine.set_volume(volume.powi(3));
        }
    });
    let weak = app.as_weak();
    playback.on_toggle_shuffle(move || {
        if let Some(app) = weak.upgrade() {
            next_shuffle(&app);
        }
    });
    playback.on_cycle_repeat(|| {
        if let Some(repeat) = with(|state| state.now.repeat) {
            send(Command::SetRepeat(match repeat {
                Repeat::Off => Repeat::All,
                Repeat::All => Repeat::One,
                Repeat::One => Repeat::Off,
            }));
        }
    });
    playback.on_play_collection(|id| play_list(id, None));
    playback.on_play_track(|track| {
        if let Some(id) = library::owner_of(track) {
            play_list(id, Some(track));
        }
    });
    on!(playback.on_skip, c, |c, app, seconds| {
        let by = seconds * 1000;
        match whole() {
            Some((context, before, total)) => {
                let now = before + u64::from(with(|state| state.position_ms()).unwrap_or(0));
                let to = now.saturating_add_signed(by.into()).min(total);
                go_in_story(&app, &context, before, to);
            }
            None => send(Command::Skip(by)),
        }
    });
    on!(playback.on_cycle_speed, c, |c, app| {
        crate::usage::used("speed");
        let speed = with(|state| {
            state.speed = (state.speed + 1) % SPEEDS.len();
            state.engine.set_speed(SPEEDS[state.speed].0);
            SPEEDS[state.speed].1
        });
        app.global::<Playback>()
            .set_speed(speed.unwrap_or_default().into())
    });
}

/// The bar for the position, and what moves with it.
fn connect_time(app: &App, c: &Rc<Controller>) {
    let playback = app.global::<Playback>();
    let weak = app.as_weak();
    playback.on_seek(move |part| {
        let story = whole();
        if let Some((context, before, total)) = &story {
            let to = (f64::from(part.clamp(0.0, 1.0)) * *total as f64) as u64;
            if let Some(app) = weak.upgrade() {
                return go_in_story(&app, context, *before, to);
            }
        }
        let Some(position) = with(|state| at(part, duration_ms(&state.now))) else {
            return;
        };
        send(Command::Seek(position));
        // The answer takes a moment, in which the old place must not show.
        with(|state| {
            state.now.position_ms = position;
            state.since = Instant::now();
        });
        if let Some(app) = weak.upgrade() {
            show_position(&app);
            show_line(&app);
        }
    });
    playback.on_time_at(|part| {
        if let Some((.., total)) = whole() {
            return crate::worker::duration(at(part, total as u32)).into();
        }
        let position = with(|state| at(part, duration_ms(&state.now)));
        crate::worker::duration(position.unwrap_or(0)).into()
    });
    let weak = app.as_weak();
    playback.on_tick(move || {
        if let Some(app) = weak.upgrade() {
            show_position(&app);
            show_line(&app);
            show_sleep(&app);
            let playback = app.global::<Playback>();
            if playback.get_open() && playback.get_show_lyrics() {
                crate::usage::used("lyrics");
            }
            if playback.get_open() && playback.get_show_queue() {
                crate::usage::used("queue");
            }
        }
        if with(|state| state.saved.elapsed() > SAVE_INTERVAL) == Some(true) {
            save();
        }
    });
    on!(playback.on_lyrics_jump, c, |c, app, line| {
        let start = with(|state| state.lyrics.get(line as usize)?.start_ms).flatten();
        if let Some(start) = start {
            send(Command::Seek(start))
        }
    });
}

/// The queue.
fn connect_queue(app: &App, c: &Rc<Controller>) {
    let playback = app.global::<Playback>();
    on!(playback.on_queue_jump, c, |c, app, index| {
        save();
        let to = with(|state| state.next.get(index as usize).map(|item| item.uri.clone()));
        if let (Some(context), Some(Some(uri))) = (context_uri(), to) {
            drama::jumped(&context, &uri);
        }
        send(Command::JumpTo(index as usize));
        app.global::<Playback>().set_show_queue(false)
    });
    on!(playback.on_queue_remove, c, |c, app, index| send(
        Command::RemoveNext(index as usize)
    ));
    on!(playback.on_queue_move, c, |c, app, from, to| {
        // At once, as the player answers a little later.
        with(|state| {
            let mut rows = state.queue.rows();
            if (from as usize) < rows.len() && (to as usize) < rows.len() {
                let row = rows.remove(from as usize);
                rows.insert(to as usize, row);
                state.queue.set(rows);
            }
        });
        send(Command::MoveNext(from as usize, to as usize))
    });
}

/// The song, its artist and where it is from.
fn connect_song(app: &App, c: &Rc<Controller>) {
    let playback = app.global::<Playback>();
    on!(playback.on_opened, c, |c, app| load_extras(&c, &app));
    on!(
        playback.on_save_cover,
        c,
        |c, app| if let Some(item) = current() {
            artwork::keep(
                &c,
                &app,
                item.cover_url,
                &format!("{} - {}", item.artist, item.title),
            );
        }
    );
    on!(playback.on_toggle_liked, c, |c, app| toggle_liked(&c, &app));
    on!(playback.on_device_menu, c, |c, app| {
        let devices = with(|state| state.devices.clone());
        crate::menu::device_menu(&app, devices.unwrap_or_default())
    });
    on!(playback.on_sleep_menu, c, |c, app| crate::menu::sleep_menu(
        &app
    ));
    on!(playback.on_menu, c, |c, app| {
        if let Some(item) = current() {
            crate::menu::playing_menu(&app, item)
        }
    });
    on!(playback.on_share, c, |c, app| {
        if let Some(item) = current() {
            pages::share(&app, &item.uri)
        }
    });
    on!(playback.on_open_about, c, |c, app| {
        let about = with(|state| state.about.clone()).flatten();
        match about {
            Some(artist) => pages::open_uri(&c, &app, &artist.uri, &artist.title),
            None => open_context(&c, &app),
        }
    });
    on!(playback.on_follow_about, c, |c, app| {
        if let Some(artist) = with(|state| state.about.clone()).flatten() {
            let saved = account::is_saved(&artist.uri);
            account::set_saved(&c, &app, &artist, !saved);
            app.global::<Playback>().set_about_followed(!saved)
        }
    });
    on!(playback.on_open_context, c, |c, app| open_context(&c, &app));
}

fn open_context(c: &Rc<Controller>, app: &App) {
    let Some(context) = with(|state| state.now.context.clone()) else {
        return;
    };
    let uri = context.uri.trim_end_matches(":top");
    if Kind::of(uri).is_some() {
        pages::open_uri(c, app, uri, &context.title);
    }
}
