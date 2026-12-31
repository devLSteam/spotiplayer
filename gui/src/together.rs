//! Playing the same in time with other phones in the same Wi-Fi. One of them
//! hosts, see the player.

use std::cell::RefCell;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use slint::{ComponentHandle, Weak};
use spotiplayer_core::connect::{Elsewhere, Order};
use spotiplayer_player::together::{
    find_hosts, host_at, own_address, GroupEvent, Guesting, Host, Lag, OnGroupEvent, Shown, Wish,
};
use spotiplayer_player::{Snapshot, Status};

use crate::platform::Remote;
use crate::{menu, pages, platform, playback, App, Controller, Sheet};

/// Stands for the host among the devices.
pub const HOST: &str = "together";
const STEP_MS: i32 = 10;
const MOST_MS: i32 = 1000;

#[derive(Default)]
struct State {
    host: Option<Host>,
    /// Who plays along here.
    names: Vec<String>,
    /// Who hosts, while playing along.
    along_with: String,
    playing: Option<Elsewhere>,
    found: Vec<(String, SocketAddr)>,
    lag: Lag,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Buttons outside of the app must not wait for the window.
static GUEST: Mutex<Option<Guesting>> = Mutex::new(None);

fn guest() -> MutexGuard<'static, Option<Guesting>> {
    GUEST.lock().unwrap_or_else(PoisonError::into_inner)
}

fn name() -> String {
    platform::device_name().unwrap_or_else(|| "Computer".into())
}

/// What the menu shows.
pub struct Menu {
    pub about: String,
    /// The choices and what they say.
    pub choices: Vec<(String, String)>,
}

fn contents(state: &State, lag_ms: i32, address: Option<String>) -> Menu {
    let mut choices = Vec::new();
    let mut add = |id: &str, text: &str| choices.push((id.to_string(), text.to_string()));
    let (hosting, along) = (state.host.is_some(), !state.along_with.is_empty());
    let about = if hosting {
        add("stop", "Stop playing together");
        match (state.names.is_empty(), address) {
            (false, _) => format!("In time with {}", state.names.join(", ")),
            (true, Some(address)) => format!("Open this on the other device. Address: {address}"),
            (true, None) => "Open this on the other device".into(),
        }
    } else if along {
        add("leave", "Stop playing along");
        format!("Playing along with {}", state.along_with)
    } else {
        for (name, address) in &state.found {
            add(&address.to_string(), &format!("Play along with {name}"));
        }
        add("host", "Let others play along");
        add("type", "Type in an address");
        "Several devices in one Wi-Fi, all in the same beat".into()
    };
    if hosting || along || lag_ms != 0 {
        add("late", &format!("This device is too late ({lag_ms} ms)"));
        add("early", "This device is too early");
    }
    Menu { about, choices }
}

fn show_menu(app: &App, c: &Controller) {
    let lag = c.settings.borrow().lag_ms;
    let hosting = STATE.with_borrow(|state| state.host.is_some());
    let address = hosting.then(own_address).flatten();
    let menu = STATE.with_borrow(|state| contents(state, lag, address.map(|a| a.to_string())));
    menu::together_menu(app, menu);
}

/// Shows the menu, and those that can be joined as soon as they are found.
pub fn open(c: &Rc<Controller>, app: &App) {
    show_menu(app, c);
    let busy = STATE.with_borrow(|state| state.host.is_some() || !state.along_with.is_empty());
    if busy {
        return;
    }
    let weak = app.as_weak();
    std::thread::spawn(move || {
        platform::set_multicast(true);
        let found = find_hosts();
        let _ = weak.upgrade_in_event_loop(move |app| {
            let new = STATE.with_borrow_mut(|state| {
                if state.host.is_none() {
                    platform::set_multicast(false);
                }
                let new = state.found != found;
                state.found = found;
                new
            });
            if new && app.global::<Sheet>().get_open() && menu::shows_together() {
                playback::with_controller(|c| show_menu(&app, c));
            }
        });
    });
}

pub fn chosen(c: &Rc<Controller>, app: &App, action: &str) {
    match action {
        "host" => host(c, app),
        "stop" | "leave" => leave(app),
        "type" => {
            let c = c.clone();
            pages::ask_text(
                app,
                "Play along",
                "Join",
                "Address, such as 192.168.1.20",
                move |app, text| match host_at(&text) {
                    Some(address) => join(&c, app, text.trim().into(), address),
                    None => app.set_notice("This is not an address".into()),
                },
            );
        }
        "late" | "early" => {
            let by = if action == "late" { STEP_MS } else { -STEP_MS };
            c.change_settings(|s| s.lag_ms = (s.lag_ms + by).clamp(-MOST_MS, MOST_MS));
            show_menu(app, c);
        }
        address => {
            let host = STATE.with_borrow(|state| {
                let mut found = state.found.iter();
                found.find(|(_, at)| at.to_string() == address).cloned()
            });
            if let Some((name, address)) = host {
                join(c, app, name, address);
            }
        }
    }
}

/// The user may have changed it.
pub fn set_lag(ms: i32) {
    STATE.with_borrow(|state| state.lag.set(ms));
}

fn events(app: &App) -> OnGroupEvent {
    let weak = app.as_weak();
    Arc::new(move |event| receive(&weak, event))
}

fn receive(app: &Weak<App>, event: GroupEvent) {
    // Has to work without the window, too.
    if let GroupEvent::Wish(wish) = event {
        playback::remote(match wish {
            Wish::Play => Remote::Play,
            Wish::Pause => Remote::Pause,
            Wish::Next => Remote::Next,
            Wish::Previous => Remote::Previous,
            Wish::Seek(position) => Remote::Seek(position),
        });
        return;
    }
    let _ = app.upgrade_in_event_loop(move |app| match event {
        GroupEvent::Devices(names) => {
            let more = STATE.with_borrow_mut(|state| {
                let more = names.len() > state.names.len();
                state.names.clone_from(&names);
                state.host.is_some() && more
            });
            if let Some(name) = names.last().filter(|_| more) {
                app.set_notice(format!("{name} plays along").into());
                crate::look::play(crate::Feel::Done);
            }
        }
        GroupEvent::Shown(shown) => {
            let playing = elsewhere(shown);
            // It may be faster than the news that joining worked.
            STATE.with_borrow_mut(|state| state.playing = Some(playing.clone()));
            if guest().is_some() {
                playback::show_along(&app, Some(playing));
            }
        }
        GroupEvent::Over => {
            if guest().is_some() {
                leave(&app);
                app.set_notice("The other device has stopped".into());
            }
        }
        GroupEvent::Wish(_) => {}
    });
}

fn elsewhere(shown: Shown) -> Elsewhere {
    Elsewhere {
        device: HOST.into(),
        context: String::new(),
        uri: shown.uri,
        title: shown.title,
        artist: shown.artist,
        cover_url: shown.cover_url,
        playing: shown.playing,
        position_ms: shown.position_ms,
        duration_ms: shown.duration_ms,
        shuffle: false,
        repeat_all: false,
        repeat_one: false,
        next: Vec::new(),
        queued: 0,
    }
}

fn host(c: &Rc<Controller>, app: &App) {
    let lag = STATE.with_borrow(|state| state.lag.clone());
    platform::set_multicast(true);
    match playback::host(&name(), lag, events(app)) {
        Ok(host) => {
            crate::usage::used("in_time");
            STATE.with_borrow_mut(|state| {
                state.names.clear();
                state.host = Some(host);
            });
            playback::tell_system();
            show_menu(app, c);
        }
        Err(e) => {
            platform::set_multicast(false);
            app.set_message(format!("Cannot let others play along: {e}").into());
        }
    }
}

fn join(_c: &Rc<Controller>, app: &App, host: String, address: SocketAddr) {
    leave(app);
    playback::send(spotiplayer_player::Command::Pause);
    app.set_notice(format!("Joining {host}").into());
    let lag = STATE.with_borrow(|state| state.lag.clone());
    let (events, weak) = (events(app), app.as_weak());
    std::thread::spawn(move || {
        let joined = Guesting::join(address, &name(), lag, events);
        let failed = match joined {
            Ok(joined) => {
                *self::guest() = Some(joined);
                None
            }
            Err(e) => Some(e.to_string()),
        };
        let _ = weak.upgrade_in_event_loop(move |app| match failed {
            None => {
                crate::usage::used("in_time");
                app.set_notice(format!("Playing along with {host}").into());
                let playing = STATE.with_borrow_mut(|state| {
                    state.along_with = host;
                    state.playing.take()
                });
                playback::show_along(&app, playing);
            }
            Some(e) => app.set_message(format!("Cannot join {host}: {e}").into()),
        });
    });
}

/// Alone again.
pub fn leave(app: &App) {
    let hosted = STATE.with_borrow_mut(|state| {
        state.along_with.clear();
        state.names.clear();
        state.host.take()
    });
    if hosted.is_some() {
        platform::set_multicast(false);
        playback::play_alone();
    }
    let along = guest().take();
    if along.is_some() {
        playback::show_along(app, None);
    }
}

/// Whether others play along with this device.
pub fn is_hosting() -> bool {
    STATE.with_borrow(|state| state.host.is_some())
}

/// With whom this device plays along.
pub fn host_name() -> String {
    STATE.with_borrow(|state| state.along_with.clone())
}

/// Tells the others what plays here.
pub fn tell(now: &Snapshot, position_ms: u32) {
    STATE.with_borrow(|state| {
        let Some(host) = &state.host else { return };
        let item = now.item.clone().unwrap_or_default();
        host.show(&Shown {
            uri: item.uri,
            title: item.title,
            artist: item.artist,
            cover_url: item.cover_url,
            duration_ms: item.duration_ms,
            position_ms,
            playing: matches!(now.status, Status::Playing | Status::Loading),
        });
    });
}

/// Passes on what the user wants from the host.
pub fn order(order: &Order) {
    let wish = match order {
        Order::Resume => Wish::Play,
        Order::Pause => Wish::Pause,
        Order::Next => Wish::Next,
        Order::Previous => Wish::Previous,
        Order::Seek(position) => Wish::Seek(*position),
        _ => return,
    };
    if let Some(guest) = &*guest() {
        guest.wish(wish);
    }
}

/// A button outside of the app. False if it is for the player here.
pub fn remote(command: &Remote) -> bool {
    let guest = guest();
    let Some(guest) = &*guest else { return false };
    match command {
        Remote::Play => guest.wish(Wish::Play),
        Remote::Pause => guest.wish(Wish::Pause),
        Remote::Next => guest.wish(Wish::Next),
        Remote::Previous => guest.wish(Wish::Previous),
        Remote::Seek(position) => guest.wish(Wish::Seek(*position)),
        Remote::Duck(on) => guest.duck(*on),
        Remote::Jump(_) => {}
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_what_makes_sense() {
        let ids = |menu: Menu| {
            let ids = menu.choices.into_iter().map(|(id, _)| id);
            ids.collect::<Vec<_>>()
        };
        let mut state = State::default();
        assert_eq!(ids(contents(&state, 0, None)), ["host", "type"]);
        state.found = vec![("Kitchen".into(), "10.0.0.2:47831".parse().unwrap())];
        let menu = contents(&state, 0, None);
        assert_eq!(menu.choices[0].1, "Play along with Kitchen");
        assert_eq!(ids(menu), ["10.0.0.2:47831", "host", "type"]);
        state.along_with = "Kitchen".into();
        assert_eq!(ids(contents(&state, 0, None)), ["leave", "late", "early"]);
    }
}
