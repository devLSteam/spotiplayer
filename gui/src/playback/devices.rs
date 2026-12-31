//! Which device plays: this one, another one of the account, or several in time.

use std::rc::Rc;
use std::sync::{Mutex, PoisonError};

use slint::ComponentHandle;
use spotiplayer_core::connect::{Ask, Device, Elsewhere, Load, Order, MAX_NEXT};
use spotiplayer_core::youtube;
use spotiplayer_player::together::{Host, Lag, OnGroupEvent};
use spotiplayer_player::{Command, Context, Item, Repeat, Snapshot, Status};

use super::{casts, duration_ms, show, show_queue, with, State};
use crate::{connect, platform, together, App, Controller, Playback};

pub(super) fn send_on(command: Command) {
    let elsewhere = with(|state| {
        Some((
            state.elsewhere.clone()?,
            state.now.clone(),
            state.position_ms(),
        ))
    });
    match elsewhere.flatten() {
        // The host plays what it wants, so this is for here.
        Some((device, ..))
            if device == together::HOST && matches!(command, Command::Open { .. }) =>
        {
            if let Some(app) = with(|state| state.controller.app.upgrade()).flatten() {
                together::leave(&app);
            }
            with(|state| state.engine.send(command));
        }
        Some((device, now, position)) => match &command {
            // Other devices only know Spotify.
            Command::Open { items, .. } if items.iter().any(|item| youtube::is(&item.uri)) => {
                tell(&device, now, position, Command::Pause);
                with(|state| state.engine.send(command));
            }
            Command::Enqueue(items) if items.iter().any(|item| youtube::is(&item.uri)) => {
                if let Some(app) = with(|state| state.controller.app.upgrade()).flatten() {
                    app.set_message("Other devices cannot play YouTube Music".into());
                }
            }
            _ => tell(&device, now, position, command),
        },
        None => drop(with(|state| state.engine.send(command))),
    }
}

/// Spotify only knows how to replace all that comes. The last song goes if that
/// gets too long. Without knowing what comes, these are queued.
fn play_next(items: Vec<Item>, known: Option<(Vec<Item>, usize)>) -> Vec<Order> {
    let uris = items.into_iter().map(|item| item.uri);
    let Some((next, queued)) = known else {
        return uris.map(Order::Enqueue).collect();
    };
    let mut uris: Vec<String> = uris.collect();
    let queued = queued + uris.len();
    uris.extend(next.into_iter().map(|item| item.uri));
    uris.truncate(MAX_NEXT);
    vec![Order::Queue(uris, queued.min(MAX_NEXT))]
}

/// Lets another device do it. What is shown changes at once; its answer takes
/// a moment.
pub(super) fn tell(device: &str, mut now: Snapshot, position: u32, command: Command) {
    now.position_ms = position;
    let playing = now.status == Status::Playing;
    let mut orders = Vec::new();
    let mut seek = |to: u32| {
        now.position_ms = to.min(duration_ms(&now));
        Order::Seek(now.position_ms)
    };
    match command {
        Command::Toggle | Command::Play | Command::Pause => {
            let play = match command {
                Command::Toggle => !playing,
                Command::Play => true,
                _ => false,
            };
            now.status = if play {
                Status::Playing
            } else {
                Status::Paused
            };
            orders.push(if play { Order::Resume } else { Order::Pause });
        }
        Command::Next => orders.push(Order::Next),
        Command::Previous | Command::Back => orders.push(Order::Previous),
        Command::Seek(to) => orders.push(seek(to)),
        Command::Skip(by) => orders.push(seek(position.saturating_add_signed(by))),
        Command::SetShuffle(on) => {
            now.shuffle = on;
            orders.push(Order::Shuffle(on));
        }
        Command::SetRepeat(repeat) => {
            now.repeat = repeat;
            orders.push(Order::RepeatAll(repeat != Repeat::Off));
            orders.push(Order::RepeatOne(repeat == Repeat::One));
        }
        Command::Enqueue(items) => {
            orders.extend(items.into_iter().map(|item| Order::Enqueue(item.uri)));
        }
        Command::EnqueueNext(items) => {
            let known = with(|state| state.far.clone()).flatten();
            orders.extend(play_next(items, known));
        }
        Command::Open {
            context,
            items,
            start,
            position_ms,
        } => {
            let load = connect::load_of(&context, &items, start, position_ms);
            orders.push(Order::Load(load));
        }
        Command::JumpTo(index) => {
            let Some(track) = far_uri(index) else { return };
            orders.push(Order::Load(Load {
                track: Some(track),
                ..Default::default()
            }));
        }
        // These are about the player here.
        other => {
            with(|state| state.engine.send(other));
            return;
        }
    }
    for order in orders {
        if device == together::HOST {
            together::order(&order);
            continue;
        }
        connect::ask(Ask::Order(device.to_string(), order));
    }
    let app = with(|state| state.controller.app.clone());
    if let Some(app) = app.and_then(|app| app.upgrade()) {
        // Callers may hold on to something.
        let _ = app.as_weak().upgrade_in_event_loop(move |app| {
            if with(|state| state.elsewhere.is_some()) == Some(true) {
                show(&app, now);
            }
        });
    }
}

/// Starts to look for the other devices of the account.
pub fn follow_devices(c: &Rc<Controller>) {
    let Some(engine) = with(|state| state.engine.clone()) else {
        return;
    };
    let name = match platform::device_name() {
        Some(device) => format!("spotiplayer ({device})"),
        None => "spotiplayer".to_string(),
    };
    connect::start(&c.worker.handle(), engine, name);
}

pub fn forget_devices(app: &App) {
    connect::stop();
    show_devices(app, Vec::new(), None, None);
}

/// What is known about a track without asking Spotify. From any thread.
pub fn remote_item(uri: &str) -> Option<Item> {
    let last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    last.clone().filter(|item| item.uri == uri)
}

/// The last track of another device.
static LAST: Mutex<Option<Item>> = Mutex::new(None);

/// Whether what is shown plays, here or elsewhere.
pub fn shows_playing() -> bool {
    with(|state| state.now.status == Status::Playing) == Some(true)
}

/// What comes at this place of the queue that is shown.
pub fn far_uri(index: usize) -> Option<String> {
    let of = |state: &mut State| Some(state.far.as_ref()?.0.get(index)?.uri.clone());
    with(of).flatten()
}

/// The devices of the account, what one of the others plays, and what comes
/// next there if it is known.
pub fn show_devices(
    app: &App,
    devices: Vec<Device>,
    elsewhere: Option<Elsewhere>,
    next: Option<(Vec<Item>, usize)>,
) {
    let playback = app.global::<Playback>();
    // The sound comes from the host, whatever others do.
    let elsewhere = along().or(elsewhere);
    let name = elsewhere.as_ref().and_then(|elsewhere| {
        if elsewhere.device == together::HOST {
            return Some(together::host_name());
        }
        let mut devices = devices.iter();
        let device = devices.find(|device| device.id == elsewhere.device)?;
        Some(device.name.clone())
    });
    playback.set_device(name.unwrap_or_default().into());
    let change = with(|state| {
        state.devices = devices;
        state.far = next;
        let was = state.elsewhere.take();
        state.elsewhere = elsewhere.as_ref().map(|playing| playing.device.clone());
        // Playing here ends it there, which Spotify tells a little later.
        was.is_some() || state.elsewhere.is_some()
    });
    if change != Some(true) {
        casts::show_name(app);
        return;
    }
    casts::show_name(app);
    let now = match elsewhere {
        Some(playing) => {
            let item = Item {
                uri: playing.uri,
                title: playing.title,
                artist: playing.artist,
                cover_url: playing.cover_url,
                duration_ms: playing.duration_ms,
                ..Default::default()
            };
            *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(item.clone());
            Snapshot {
                item: Some(item),
                context: Context {
                    title: String::new(),
                    kind: "device".into(),
                    uri: playing.context,
                },
                status: if playing.playing {
                    Status::Playing
                } else {
                    Status::Paused
                },
                position_ms: playing.position_ms,
                shuffle: playing.shuffle,
                repeat: match (playing.repeat_one, playing.repeat_all) {
                    (true, _) => Repeat::One,
                    (_, true) => Repeat::All,
                    _ => Repeat::Off,
                },
                stops_after_track: false,
                speed: 1.0,
            }
        }
        None => with(|state| state.here.clone()).unwrap_or_default(),
    };
    show(app, now);
    show_queue(app);
}

/// What the host plays that this device plays along with.
pub fn along() -> Option<Elsewhere> {
    with(|state| state.along.clone()).flatten()
}

pub fn show_along(app: &App, playing: Option<Elsewhere>) {
    let devices = with(|state| {
        state.along = playing;
        state.devices.clone()
    });
    show_devices(app, devices.unwrap_or_default(), None, None);
}

pub fn host(name: &str, lag: Lag, event: OnGroupEvent) -> std::io::Result<Host> {
    // Only what is heard here can be shared.
    casts::stop();
    let engine = with(|state| state.engine.clone());
    let engine = engine.ok_or(std::io::ErrorKind::NotFound)?;
    engine.host(name, lag, event)
}

pub fn play_alone() {
    with(|state| state.engine.play_alone());
}

/// How loud the other device is that plays, if that can be changed.
pub fn device_volume() -> Option<f32> {
    if casts::is_casting() {
        return casts::volume();
    }
    with(|state| {
        let elsewhere = state.elsewhere.as_ref()?;
        let mut devices = state.devices.iter();
        devices.find(|device| device.id == *elsewhere)?.volume
    })
    .flatten()
}

pub fn set_device_volume(volume: f32) {
    if casts::is_casting() {
        return casts::set_volume(volume);
    }
    let device = with(|state| {
        let elsewhere = state.elsewhere.clone()?;
        let mut devices = state.devices.iter_mut();
        let device = devices.find(|device| device.id == elsewhere)?;
        device.volume = Some(volume);
        Some(elsewhere)
    });
    if let Some(device) = device.flatten() {
        connect::ask(Ask::Volume(device, volume));
    }
}

pub fn pick_device(app: &App, devices: &[Device], id: &str) {
    if casts::pick(app, id) {
        return;
    }
    let Some(device) = devices.iter().find(|device| device.id == id) else {
        return;
    };
    let casting = casts::is_casting();
    if casting {
        casts::stop();
    }
    if !device.active && !(casting && device.this) {
        crate::usage::used("connect");
        let elsewhere = with(|state| state.elsewhere.is_some());
        connect::move_to(device, elsewhere == Some(true));
        let name = if device.this {
            platform::THIS_DEVICE.to_lowercase()
        } else {
            device.name.clone()
        };
        app.set_notice(format!("Moving the music to {name}").into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puts_songs_before_what_comes_elsewhere() {
        let item = |uri: &str| Item {
            uri: uri.into(),
            ..Default::default()
        };
        let uris = |uris: &[&str]| uris.iter().map(|uri| uri.to_string()).collect::<Vec<_>>();
        let known = (vec![item("q"), item("x")], 1);
        assert_eq!(
            play_next(vec![item("a"), item("b")], Some(known)),
            [Order::Queue(uris(&["a", "b", "q", "x"]), 3)]
        );
        let queued = Order::Enqueue("a".into());
        assert_eq!(play_next(vec![item("a")], None), [queued]);
        let long = (vec![item("x"); MAX_NEXT], 0);
        let orders = play_next(vec![item("a")], Some(long));
        assert!(matches!(&orders[..], [Order::Queue(next, 1)] if next.len() == MAX_NEXT));
    }
}
