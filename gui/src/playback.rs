//! Connects the player with the window and the system. UI thread only, except
//! for the hooks at the end.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};
use spotidownloader_core::browse::{self, Entry, Kind};
use spotidownloader_core::connect::{Ask, Device, Elsewhere, Load, Order};
use spotidownloader_core::studio::Studio;
use spotidownloader_core::{guess_words, CancellationToken, Client, Job, Line, Word};
use spotidownloader_player::together::{Host, Lag, OnGroupEvent};
use spotidownloader_player::{
    Command, Context, Engine, Event, Gains, Hooks, Item, Media, Mix, Repeat, Snapshot, Status,
    Streaming, Watch,
};

use crate::artwork::{self, Artwork};
use crate::covers::{self, EntryModel, Row};
use crate::platform::{self, NowPlaying, Remote};
use crate::worker::Worker;
use crate::{
    account, canvas, connect, drama, jam, library, mix, pages, recap, smart, tempo, together,
    widgets, wishes, App, Controller, Playback, SungWord,
};

/// How much of the queue survives a restart.
const MAX_SAVED: usize = 500;
/// How much of the queue is shown.
const MAX_SHOWN: usize = 50;
const SPEEDS: [(f32, &str); 6] = [
    (1.0, "1×"),
    (1.2, "1.2×"),
    (1.5, "1.5×"),
    (2.0, "2×"),
    (0.5, "0.5×"),
    (0.8, "0.8×"),
];
/// So the last position is not lost if the system ends the app.
const SAVE_INTERVAL: Duration = Duration::from_secs(30);

/// What the player needs to know from the settings, on any thread.
#[derive(Clone, Debug)]
pub struct Preferences {
    pub output_dir: Option<PathBuf>,
    pub streaming: Streaming,
    pub mobile: Streaming,
}

pub type SharedPreferences = Arc<Mutex<Preferences>>;

struct State {
    engine: Engine,
    /// What is shown: the player here or on another device.
    now: Snapshot,
    /// The player here.
    here: Snapshot,
    devices: Vec<Device>,
    /// The other device that plays.
    elsewhere: Option<String>,
    since: Instant,
    /// Until when the statistics know what was heard.
    counted: Instant,
    next: Vec<Item>,
    queued: usize,
    /// The file with the cover, for the system.
    cover: Option<PathBuf>,
    /// Covers around the current one, by their address.
    ready: VecDeque<(String, Artwork, PathBuf)>,
    saved: Instant,
    controller: Rc<Controller>,
    queue: Rc<EntryModel>,
    /// The words of the track with this address.
    lyrics: Vec<Line>,
    lyrics_of: String,
    /// The track whose artist was looked up.
    about_of: String,
    /// The cover comes in from the other side.
    back: bool,
    /// Whom the card about the artist shows.
    about: Option<Entry>,
    speed: usize,
    /// What the engine knows of the settings.
    sound: (u32, Gains),
    sleep: Option<(Instant, CancellationToken)>,
    /// Stop after the last part of the drama.
    sleep_at_end: bool,
    /// Songs that fit are mixed into playlists.
    smart: bool,
    along: Option<Elsewhere>,
    /// What comes next on another device, and how much of it was queued.
    far: Option<(Vec<Item>, usize)>,
    /// The list that got some, or is about to.
    mixing: String,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<T>(read: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.with_borrow_mut(|state| state.as_mut().map(read))
}

pub fn with_controller(act: impl FnOnce(&Rc<Controller>)) {
    if let Some(c) = with(|state| state.controller.clone()) {
        act(&c);
    }
}

pub fn send(command: Command) {
    let back = matches!(command, Command::Previous | Command::Back);
    with(|state| state.back = back);
    // In a Jam of somebody else, the host has to do most of it.
    let command = match command {
        Command::Skip(by) if jam::is_guest() && along().is_none() => {
            let position = with(|state| state.position_ms()).unwrap_or_default();
            Command::Seek(position.saturating_add_signed(by))
        }
        command => command,
    };
    if along().is_none() {
        jam::pass(command).into_iter().for_each(send_on);
    } else {
        send_on(command);
    }
}

fn send_on(command: Command) {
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
        Some((device, now, position)) => tell(&device, now, position, command),
        None => drop(with(|state| state.engine.send(command))),
    }
}

/// Lets another device do it. What is shown changes at once; its answer takes
/// a moment.
fn tell(device: &str, mut now: Snapshot, position: u32, command: Command) {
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

/// Crossfade in seconds and the gains of the equalizer.
pub fn set_sound(crossfade: u32, gains: Gains) {
    with(|state| {
        if state.sound != (crossfade, gains) {
            state.sound = (crossfade, gains);
            state.engine.set_crossfade(crossfade * 1000);
            state.engine.set_equalizer(gains);
        }
    });
}

/// The list that plays here, and the song in the player with those that follow.
pub fn coming(count: usize) -> Option<(String, Vec<String>)> {
    with(|state| {
        let songs = state.here.item.iter().chain(&state.next).take(count + 1);
        let songs = songs.map(|item| item.uri.clone()).collect();
        (state.here.context.uri.clone(), songs)
    })
}

pub fn set_mix(mix: Option<Mix>) {
    with(|state| state.engine.set_mix(mix));
}

pub fn show_tempo(app: &App) {
    tempo::show(app, app.global::<Playback>().get_uri().as_str());
}

pub fn set_studio(studio: Studio) {
    with(|state| state.engine.set_studio(studio));
}

/// What the sound does right now, if it is made here.
pub fn watch<T>(look: impl FnOnce(&Watch) -> T) -> Option<T> {
    with(|state| {
        state
            .elsewhere
            .is_none()
            .then(|| look(state.engine.watch()))
    })
    .flatten()
}

/// Starts to look for the other devices of the account.
pub fn follow_devices(c: &Rc<Controller>) {
    let Some(engine) = with(|state| state.engine.clone()) else {
        return;
    };
    let name = match platform::device_name() {
        Some(device) => format!("spotidownloader ({device})"),
        None => "spotidownloader".to_string(),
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
    playback.set_can_connect(!devices.is_empty());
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
        return;
    }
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
    let engine = with(|state| state.engine.clone());
    let engine = engine.ok_or(std::io::ErrorKind::NotFound)?;
    engine.host(name, lag, event)
}

pub fn play_alone() {
    with(|state| state.engine.play_alone());
}

/// How loud the other device is that plays, if that can be changed.
pub fn device_volume() -> Option<f32> {
    with(|state| {
        let elsewhere = state.elsewhere.as_ref()?;
        let mut devices = state.devices.iter();
        devices.find(|device| device.id == *elsewhere)?.volume
    })
    .flatten()
}

pub fn set_device_volume(volume: f32) {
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
    let Some(device) = devices.iter().find(|device| device.id == id) else {
        return;
    };
    if !device.active {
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

pub fn start(app: &App, controller: &Rc<Controller>) {
    let worker = &controller.worker;
    let preferences = controller.preferences.clone();
    let engine = worker.start_player(hooks(app, worker, preferences));
    let queue = EntryModel::new(covers::ROW);
    app.global::<Playback>()
        .set_queue(ModelRc::from(queue.clone()));
    STATE.set(Some(State {
        engine,
        now: Snapshot::default(),
        here: Snapshot::default(),
        devices: Vec::new(),
        elsewhere: None,
        since: Instant::now(),
        counted: Instant::now(),
        next: Vec::new(),
        queued: 0,
        cover: None,
        ready: VecDeque::new(),
        saved: Instant::now(),
        controller: controller.clone(),
        queue,
        lyrics: Vec::new(),
        lyrics_of: String::new(),
        about_of: String::new(),
        back: false,
        about: None,
        speed: 0,
        sound: Default::default(),
        sleep: None,
        sleep_at_end: false,
        smart: false,
        along: None,
        far: None,
        mixing: String::new(),
    }));
    connect_callbacks(app);
    platform::on_player_command(remote);
    // Commands from outside must not wait for the window.
    let _ = REMOTE.set(with(|state| state.engine.clone()).expect("just set"));
    restore();
}

static REMOTE: OnceLock<Engine> = OnceLock::new();
/// How loud the music stays while another app talks.
const DUCKED: f32 = 0.2;

pub fn remote(command: Remote) {
    if together::remote(&command) {
        return;
    }
    let Some(engine) = REMOTE.get() else { return };
    let command = match command {
        Remote::Play => Command::Play,
        Remote::Pause => Command::Pause,
        Remote::Next => Command::Next,
        Remote::Previous => Command::Previous,
        Remote::Seek(position) => Command::Seek(position),
        Remote::Jump(index) => Command::JumpTo(index),
        Remote::Duck(on) => return engine.set_volume(if on { DUCKED } else { 1.0 }),
    };
    jam::pass(command)
        .into_iter()
        .for_each(|command| engine.send(command));
}

fn connect_callbacks(app: &App) {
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
    let weak = app.as_weak();
    playback.on_tick(move || {
        if let Some(app) = weak.upgrade() {
            show_position(&app);
            show_line(&app);
            show_sleep(&app);
        }
        if with(|state| state.saved.elapsed() > SAVE_INTERVAL) == Some(true) {
            save();
        }
    });
    playback.on_play_collection(|id| play_list(id, None));
    playback.on_play_track(|track| {
        if let Some(id) = library::owner_of(track) {
            play_list(id, Some(track));
        }
    });

    macro_rules! on {
        ($setter:ident, |$c:ident, $app:ident $(, $arg:ident)*| $body:expr) => {{
            let weak = app.as_weak();
            playback.$setter(move |$($arg),*| {
                let Some($app) = weak.upgrade() else { return };
                let Some($c) = with(|state| state.controller.clone()) else { return };
                let _ = (&$app, &$c);
                $body;
            });
        }};
    }
    on!(on_opened, |c, app| load_extras(&c, &app));
    on!(on_save_cover, |c, app| if let Some(item) = current() {
        artwork::keep(
            &c,
            &app,
            item.cover_url,
            &format!("{} - {}", item.artist, item.title),
        );
    });
    on!(on_toggle_liked, |c, app| toggle_liked(&c, &app));
    on!(on_skip, |c, app, seconds| {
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
    on!(on_lyrics_jump, |c, app, line| {
        let start = with(|state| state.lyrics.get(line as usize)?.start_ms).flatten();
        if let Some(start) = start {
            send(Command::Seek(start))
        }
    });
    on!(on_queue_jump, |c, app, index| {
        save();
        let to = with(|state| state.next.get(index as usize).map(|item| item.uri.clone()));
        if let (Some(context), Some(Some(uri))) = (context_uri(), to) {
            drama::jumped(&context, &uri);
        }
        send(Command::JumpTo(index as usize));
        app.global::<Playback>().set_show_queue(false)
    });
    on!(on_queue_remove, |c, app, index| send(Command::RemoveNext(
        index as usize
    )));
    on!(on_queue_move, |c, app, from, to| {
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
    on!(on_cycle_speed, |c, app| {
        let speed = with(|state| {
            state.speed = (state.speed + 1) % SPEEDS.len();
            state.engine.set_speed(SPEEDS[state.speed].0);
            SPEEDS[state.speed].1
        });
        app.global::<Playback>()
            .set_speed(speed.unwrap_or_default().into())
    });
    on!(on_device_menu, |c, app| {
        let devices = with(|state| state.devices.clone());
        crate::menu::device_menu(&app, devices.unwrap_or_default())
    });
    on!(on_sleep_menu, |c, app| crate::menu::sleep_menu(&app));
    on!(on_menu, |c, app| {
        if let Some(item) = current() {
            crate::menu::playing_menu(&app, item)
        }
    });
    on!(on_share, |c, app| {
        if let Some(item) = current() {
            pages::share(&app, &item.uri)
        }
    });
    on!(on_open_about, |c, app| {
        let about = with(|state| state.about.clone()).flatten();
        match about {
            Some(artist) => pages::open_uri(&c, &app, &artist.uri, &artist.title),
            None => open_context(&c, &app),
        }
    });
    on!(on_follow_about, |c, app| {
        if let Some(artist) = with(|state| state.about.clone()).flatten() {
            let saved = account::is_saved(&artist.uri);
            account::set_saved(&c, &app, &artist, !saved);
            app.global::<Playback>().set_about_followed(!saved)
        }
    });
    on!(on_open_context, |c, app| open_context(&c, &app));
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

pub fn current() -> Option<Item> {
    with(|state| state.now.item.clone()).flatten()
}

/// Plays a collection from the given track, or from the start.
pub fn play_list(id: i32, track: Option<i32>) {
    let Some((context, items)) = library::items(id) else {
        return;
    };
    let start = track.and_then(|track| items.iter().position(|(id, _)| *id == track));
    play(
        context,
        items.into_iter().map(|(_, item)| item).collect(),
        start,
    );
}

/// Takes what the user does not want to hear any more out of what comes.
pub fn leave_out(app: &App) {
    let next = with(|state| state.next.clone()).unwrap_or_default();
    for (index, _) in next
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, item)| wishes::avoids(item))
    {
        send(Command::RemoveNext(index));
    }
    if current().is_some_and(|item| wishes::avoids(&item)) {
        send(Command::Next);
    }
    app.set_notice("Hidden".into());
}

pub fn play(context: Context, items: Vec<Item>, start: Option<usize>) {
    // What the user picked plays in any case.
    let (mut items, mut start) = (items, start);
    // The place of what played until now.
    save();
    if items.len() > 1 && items.iter().any(wishes::avoids) {
        let before = items.iter().take(start.unwrap_or(0));
        let gone = before.filter(|item| wishes::avoids(item)).count();
        let mut index = 0;
        items.retain(|item| {
            index += 1;
            start == Some(index - 1) || !wishes::avoids(item)
        });
        start = start.map(|start| start - gone);
    }
    if items.is_empty() {
        return;
    }
    // Episodes and dramas go on where the user stopped.
    let position_ms = match drama::open(&context, &mut items, start) {
        Some((part, position_ms)) => {
            start = Some(part);
            position_ms
        }
        None => {
            drama::music_again();
            account::position(&items[start.unwrap_or(0)].uri)
        }
    };
    let uris: Vec<String> = items.iter().map(|item| item.uri.clone()).collect();
    send(Command::Open {
        context: context.clone(),
        items,
        start,
        position_ms,
    });
    if with(|state| state.smart && !jam::is_guest() && state.elsewhere.is_none()) == Some(true) {
        mix_into(context, &uris);
    }
}

pub fn context_uri() -> Option<String> {
    with(|state| state.now.context.uri.clone())
}

fn mix_into(context: Context, uris: &[String]) {
    if smart::fits(&context) {
        with(|state| state.mixing.clone_from(&context.uri));
        with_controller(|c| smart::mix(c, &context, uris));
    }
}

/// Suggestions for this list are still wanted.
pub fn is_smart(list: &str) -> bool {
    with(|state| {
        state.smart && !jam::is_guest() && state.elsewhere.is_none() && state.mixing == list
    }) == Some(true)
}

/// Off, on, and for playlists also with suggestions.
fn next_shuffle(app: &App) {
    let Some((shuffle, smart, context, uris)) = with(|state| {
        let playing = state.now.item.iter().chain(&state.next);
        let uris: Vec<String> = playing
            .filter(|item| !item.suggested)
            .map(|item| item.uri.clone())
            .collect();
        let context = state.now.context.clone();
        let may = state.elsewhere.is_none() && smart::fits(&context);
        (state.now.shuffle, state.smart, may.then_some(context), uris)
    }) else {
        return;
    };
    match (shuffle, smart, context) {
        (false, ..) => send(Command::SetShuffle(true)),
        (true, false, Some(context)) => {
            with(|state| state.smart = true);
            app.set_notice("Smart Shuffle: with songs that fit".into());
            mix_into(context, &uris);
        }
        _ => {
            if smart {
                with(|state| state.smart = false);
                send(Command::Suggest(Vec::new()));
            }
            send(Command::SetShuffle(false));
        }
    }
    show_smart(app);
}

fn show_smart(app: &App) {
    let smart = with(|state| {
        // Another device may have turned it off.
        if !state.now.shuffle && state.now.item.is_some() && state.elsewhere.is_none() {
            state.smart = false;
        }
        state.smart && state.elsewhere.is_none() && smart::fits(&state.now.context)
    });
    app.global::<Playback>().set_smart(smart == Some(true));
}

fn is_playing() -> bool {
    with(|state| matches!(state.now.status, Status::Playing | Status::Loading)) == Some(true)
}

/// Shuffle and repeat.
pub fn modes() -> Option<(bool, Repeat)> {
    with(|state| (state.now.shuffle, state.now.repeat))
}

/// The drama that plays, what came before this part, and the length of all.
fn whole() -> Option<(String, u64, u64)> {
    with(|state| {
        let context = &state.now.context.uri;
        let uri = &state.now.item.as_ref()?.uri;
        let (before, total) = drama::span(context, uri).filter(|_| drama::tells(context, uri))?;
        Some((context.clone(), before, total))
    })
    .flatten()
}

/// Goes to a place of the whole story, which may be in another part.
fn go_in_story(app: &App, context: &str, before: u64, to: u64) {
    save();
    let length = with(|state| duration_ms(&state.now)).unwrap_or(0);
    let within = to.checked_sub(before).filter(|to| *to < u64::from(length));
    match within {
        Some(to) => {
            send(Command::Seek(to as u32));
            with(|state| {
                state.now.position_ms = to as u32;
                state.since = Instant::now();
            });
            show_position(app);
        }
        None => drama::go_to(context, to),
    }
}

fn is_episode(uri: &str) -> bool {
    Kind::of(uri) == Some(Kind::Episode)
}

pub fn toggle_liked(c: &Rc<Controller>, app: &App) {
    let Some(item) = current().filter(|item| Kind::of(&item.uri) == Some(Kind::Track)) else {
        return;
    };
    let liked = account::is_saved(&item.uri);
    account::set_saved(c, app, &as_entry(&item), !liked);
    show_liked(app);
}

pub fn as_entry(item: &Item) -> Entry {
    Entry {
        uri: item.uri.clone(),
        kind: Kind::of(&item.uri).unwrap_or(Kind::Track),
        title: item.title.clone(),
        subtitle: item.artist.clone(),
        cover_url: item.cover_url.clone(),
        added_at: 0,
    }
}

pub fn show_liked(app: &App) {
    let liked = current().is_some_and(|item| account::is_saved(&item.uri));
    let playback = app.global::<Playback>();
    playback.set_liked(liked);
    playback.set_about_followed(account::is_saved(&playback.get_about_uri()));
    widgets::publish();
}

/// What the widgets show, without the statistics.
pub fn for_widgets() -> Option<widgets::Shown> {
    with(|state| {
        let app = state.controller.app.upgrade()?;
        // Without a track, the widgets keep the last one.
        let item = state.now.item.as_ref()?;
        let likable = Kind::of(&item.uri) == Some(Kind::Track);
        // Until its cover is there, the colour is that of the last track.
        let tint = state.cover.as_ref().map_or(0, |_| {
            let tint = app.global::<Playback>().get_tint();
            u32::from_be_bytes([0, tint.red(), tint.green(), tint.blue()])
        });
        Some(widgets::Shown {
            liked: likable.then(|| account::is_saved(&item.uri)),
            tint,
            next: widgets::next(&state.next),
            lyrics: match item.uri == state.lyrics_of {
                true => widgets::synced(&state.lyrics),
                false => Vec::new(),
            },
            ..Default::default()
        })
    })
    .flatten()
}

/// Gets the words and the artist, but only while the big player shows them.
const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub fn find_tempo(uri: &str) {
    with(|state| state.engine.find_tempo(uri.into()));
}

fn load_extras(c: &Rc<Controller>, app: &App) {
    let Some(item) = current() else { return };
    canvas::show(c, app, &item.uri);
    let next = with(|state| {
        let next = state.next.iter().take(Client::DETAILS);
        next.map(|item| item.uri.clone()).collect()
    });
    tempo::look_up(c, app, &item.uri, next.unwrap_or_default());
    load_lyrics(c, app, &item);
    load_about(c, app, item);
}

/// The widget shows the words without the big player.
pub fn show_lyrics_outside(c: &Rc<Controller>, app: &App) {
    if let Some(item) = current().filter(|_| platform::has_lyrics_widget()) {
        load_lyrics(c, app, &item);
    }
}

fn load_lyrics(c: &Rc<Controller>, app: &App, item: &Item) {
    let playback = app.global::<Playback>();
    let new = with(|state| {
        let new = state.lyrics_of != item.uri;
        if new {
            state.lyrics_of.clone_from(&item.uri);
            state.lyrics.clear();
        }
        new
    });
    if new != Some(true) {
        return;
    }
    playback.set_lyrics(ModelRc::default());
    playback.set_lyrics_words(ModelRc::default());
    playback.set_lyrics_line(-1);
    if Kind::of(&item.uri) != Some(Kind::Track) {
        playback.set_show_lyrics(false);
        return;
    }
    if !app.get_signed_in() {
        return;
    }
    let (asked, wanted) = (item.uri.clone(), item.uri.clone());
    c.worker.ask_kept(
        format!("lyrics {asked}"),
        MONTH,
        move |source| async move { source.lyrics(&asked).await },
        move |app, answer| {
            let lines = answer.ok().flatten().unwrap_or_default();
            let current = with(|state| {
                let current = state.lyrics_of == wanted;
                if current {
                    state.lyrics.clone_from(&lines);
                }
                current
            });
            if current != Some(true) {
                return;
            }
            let playback = app.global::<Playback>();
            playback.set_lyrics_synced(lines.iter().any(|line| line.start_ms.is_some()));
            let words: Vec<SharedString> = lines.iter().map(|l| l.text.as_str().into()).collect();
            if words.is_empty() {
                playback.set_show_lyrics(false);
            }
            playback.set_lyrics_words(words_of(&lines));
            playback.set_lyrics(ModelRc::new(VecModel::from(words)));
            show_line(app);
            widgets::publish();
        },
    );
}

fn load_about(c: &Rc<Controller>, app: &App, item: Item) {
    let new = with(|state| {
        let new = state.about_of != item.uri;
        state.about_of.clone_from(&item.uri);
        new
    });
    if new != Some(true) {
        return;
    }
    if Kind::of(&item.uri) != Some(Kind::Track) {
        with(|state| state.about = None);
        app.global::<Playback>().set_about_name(Default::default());
        return;
    }
    if !app.get_signed_in() {
        return;
    }
    let artist = library::links(&item.uri).and_then(|links| links.artists.into_iter().next());
    let known = with(|state| state.about.as_ref().map(|about| about.uri.clone())).flatten();
    if let Some(artist) = &artist {
        if known.as_ref() == Some(&artist.uri) {
            return;
        }
    }
    let uri = item.uri.clone();
    c.worker.ask_kept(
        format!("about {uri}"),
        MONTH,
        move |source| async move {
            let artist = match artist {
                Some(artist) => Some(artist.uri),
                // Not known for what was queued before the last start.
                None => {
                    let job: Job = Job::of(&uri)?;
                    let details = source.details(&[job]).await?;
                    let details = details.into_iter().next().flatten();
                    details.and_then(|d| Some(d.artists.into_iter().next()?.uri))
                }
            };
            match artist {
                Some(artist) => source.about(&artist).await.map(Some),
                None => Ok(None),
            }
        },
        move |app, answer| {
            if with(|state| state.about_of == item.uri) == Some(true) {
                show_about(app, answer.ok().flatten());
            }
        },
    );
}

fn show_about(app: &App, page: Option<browse::ArtistPage>) {
    let playback = app.global::<Playback>();
    let page = page.unwrap_or_default();
    playback.set_about_uri(page.uri.as_str().into());
    playback.set_about_name(page.name.as_str().into());
    playback.set_about_text(page.about.as_str().into());
    playback.set_about_followed(account::is_saved(&page.uri));
    playback.set_about_cover(Image::default());
    let entry = Entry {
        uri: page.uri.clone(),
        kind: Kind::Artist,
        title: page.name,
        cover_url: page.cover_url.clone(),
        ..Default::default()
    };
    with(|state| state.about = Some(entry).filter(|artist| !artist.uri.is_empty()));
    let worker = with(|state| state.controller.worker.handle());
    if let (Some(url), Some(worker)) = (page.cover_url, worker) {
        worker.load_image(url, covers::WIDE, move |app, art| {
            let playback = app.global::<Playback>();
            if let Some(art) = art.filter(|_| playback.get_about_uri() == page.uri) {
                playback.set_about_cover(Image::from_rgb8(art.pixels));
            }
        });
    }
}

/// How often the lyrics page asks for the position, in milliseconds.
const TICK_MS: i32 = 200;

/// The last line that has begun.
fn line_at(lines: &[Line], position_ms: u32) -> i32 {
    let begun = |line: &Line| line.start_ms.is_some_and(|start| start <= position_ms);
    lines.partition_point(begun) as i32 - 1
}

/// The words of all lines with their estimated times.
fn words_of(lines: &[Line]) -> ModelRc<ModelRc<SungWord>> {
    let word = |word: Word| SungWord {
        text: word.text.into(),
        spaced: word.spaced,
        start: word.start_ms as i32,
        length: word.length_ms as i32,
    };
    let of_line = |(index, line): (usize, &Line)| {
        let next = lines.get(index + 1).and_then(|next| next.start_ms);
        let length = next
            .zip(line.start_ms)
            .map(|(next, start)| next.saturating_sub(start));
        let words = guess_words(&line.text, length).into_iter().map(word);
        ModelRc::new(VecModel::from(words.collect::<Vec<_>>()))
    };
    let all: Vec<_> = lines.iter().enumerate().map(of_line).collect();
    ModelRc::new(VecModel::from(all))
}

fn show_line(app: &App) {
    let playback = app.global::<Playback>();
    if !playback.get_open() {
        return;
    }
    // A little early, as reading takes its time.
    let line = with(|state| line_at(&state.lyrics, state.position_ms() + 150));
    let line = line.unwrap_or(-1);
    let begun = usize::try_from(line).unwrap_or(usize::MAX);
    let ms = with(|state| {
        let start = state.lyrics.get(begun)?.start_ms?;
        let now = state.position_ms().saturating_sub(start) as i32;
        let playing = state.now.status == Status::Playing;
        Some(if playing { now + TICK_MS } else { now })
    });
    playback.set_lyrics_ms(ms.flatten().unwrap_or(0));
    if playback.get_lyrics_line() != line {
        playback.set_lyrics_line(line);
    }
}

/// Stops the music later, or at the end of the track for 0 minutes. `None`
/// turns it off.
pub fn sleep(app: &App, minutes: Option<u64>) {
    with(|state| {
        if let Some((_, cancel)) = state.sleep.take() {
            cancel.cancel();
        }
        state.sleep_at_end = false;
        state
            .engine
            .send(Command::StopAfterTrack(minutes == Some(0)));
        if let Some(minutes) = minutes.filter(|minutes| *minutes > 0) {
            let time = Duration::from_secs(minutes * 60);
            let engine = state.engine.clone();
            let after = state.controller.worker.handle();
            let cancel = after.after(time, move || engine.send(Command::Pause));
            state.sleep = Some((Instant::now() + time, cancel));
        }
    });
    show_sleep(app);
}

/// Whether a drama plays, which has an end of its own.
pub fn tells_story() -> bool {
    whole().is_some()
}

pub fn sleep_at_end(app: &App) {
    sleep(app, None);
    let last = context_uri()
        .zip(current())
        .is_some_and(|(context, item)| drama::is_last(&context, &item.uri));
    if last {
        return sleep(app, Some(0));
    }
    with(|state| state.sleep_at_end = true);
    show_sleep(app);
}

fn show_sleep(app: &App) {
    let text = with(|state| {
        if state.sleep_at_end {
            return "Stops after this episode".to_string();
        }
        if state.now.stops_after_track {
            return "Stops after this track".to_string();
        }
        let left = state.sleep.as_ref().map(|(end, _)| {
            let left = end.saturating_duration_since(Instant::now());
            left.as_secs().div_ceil(60)
        });
        match left {
            Some(0) | None => {
                state.sleep = None;
                String::new()
            }
            Some(minutes) => format!("Stops in {minutes} min"),
        }
    });
    let text = SharedString::from(text.unwrap_or_default());
    let playback = app.global::<Playback>();
    if playback.get_sleep() != text {
        playback.set_sleep(text);
    }
}

fn show_queue(app: &App) {
    let shown = with(|state| {
        let (next, queued) = match (&state.elsewhere, &state.far) {
            (None, _) => (state.next.as_slice(), state.queued),
            (_, Some((next, queued))) => (next.as_slice(), *queued),
            _ => (Default::default(), 0),
        };
        let shown = next.iter().take(MAX_SHOWN);
        let rows = shown.map(|item| Row {
            note: match item.suggested {
                true => format!("Suggested • {}", item.artist),
                false => item.artist.clone(),
            },
            entry: as_entry(&library::item(&item.uri).unwrap_or_else(|| item.clone())),
            ..Default::default()
        });
        state.queue.set(rows.collect());
        (queued.min(MAX_SHOWN), next.len().saturating_sub(MAX_SHOWN))
    });
    if let Some((queued, more)) = shown {
        let playback = app.global::<Playback>();
        playback.set_queued(queued as i32);
        playback.set_queue_more(more as i32);
    }
}

fn duration_ms(now: &Snapshot) -> u32 {
    now.item.as_ref().map_or(0, |item| item.duration_ms)
}

fn at(part: f32, duration: u32) -> u32 {
    (part.clamp(0.0, 1.0) as f64 * duration as f64) as u32
}

impl State {
    fn position_ms(&self) -> u32 {
        let position = self.now.position_ms;
        if self.now.status != Status::Playing {
            return position;
        }
        let elapsed = self.since.elapsed().as_millis() as f32 * self.now.speed;
        let position = position.saturating_add(elapsed as u32);
        match duration_ms(&self.now) {
            0 => position,
            duration => position.min(duration),
        }
    }
}

/// Notices when the last part of a drama is over, and stops before anything
/// else plays if the user wants that.
fn end_story(old: &Snapshot, now: &Snapshot, position: u32, changed: bool) {
    // The clock of this app may be a little behind.
    const CLOSE_MS: u32 = 3000;
    if let Some(item) = &old.item {
        let context = &old.context;
        let gone = changed || (now.status == Status::Paused && now.position_ms == 0);
        let end = position + CLOSE_MS >= item.duration_ms && item.duration_ms > 0;
        if gone && end && old.status == Status::Playing && drama::ended(&context.uri, &item.uri) {
            // Not if other music goes on.
            if now.status == Status::Paused {
                with_controller(|c| drama::offer_next(c, context, &item.uri));
            }
        }
    }
    let last = |item: &Item| drama::is_last(&now.context.uri, &item.uri);
    if with(|state| state.sleep_at_end) == Some(true) && now.item.as_ref().is_some_and(last) {
        with(|state| {
            state.sleep_at_end = false;
            state.engine.send(Command::StopAfterTrack(true));
        });
    }
}

fn show_position(app: &App) {
    let Some((position, duration)) = with(|state| (state.position_ms(), duration_ms(&state.now)))
    else {
        return;
    };
    let (position, duration) = match whole() {
        Some((_, before, total)) => ((before + u64::from(position)) as u32, total as u32),
        None => (position, duration),
    };
    let playback = app.global::<Playback>();
    playback.set_progress(position as f32 / duration.max(1) as f32);
    let text: SharedString = crate::worker::duration(position).into();
    if playback.get_position() != text {
        playback.set_position(text);
    }
}

/// Tells the statistics about what still plays.
pub fn count_heard() {
    let heard = with(|state| {
        let counts = state.elsewhere.is_none() && state.now.status == Status::Playing;
        let ms = state.counted.elapsed().as_millis() as u64;
        state.counted = Instant::now();
        let item = state.now.item.clone().filter(|_| counts);
        item.map(|item| (item, state.now.context.clone(), ms))
    });
    if let Some((item, context, ms)) = heard.flatten() {
        recap::heard(&item, &context, ms, false);
    }
}

fn show(app: &App, mut now: Snapshot) {
    // The list may have learned the names after the track was queued.
    if let Some(item) = &mut now.item {
        if let Some(known) = library::item(&item.uri).filter(|known| !known.title.is_empty()) {
            *item = Item {
                suggested: item.suggested,
                spoken: item.spoken,
                ..known
            };
        }
    }
    let Some((old, heard, here, position)) = with(|state| {
        let position = state.position_ms();
        let heard = match state.now.status {
            Status::Playing => state.counted.elapsed().as_millis() as u64,
            _ => 0,
        };
        state.counted = Instant::now();
        state.since = Instant::now();
        let old = std::mem::replace(&mut state.now, now.clone());
        (old, heard, state.elsewhere.is_none(), position)
    }) else {
        return;
    };
    let playback = app.global::<Playback>();
    let item = now.item.clone().unwrap_or_default();
    playback.set_active(now.item.is_some());
    playback.set_playing(matches!(now.status, Status::Playing | Status::Loading));
    playback.set_loading(now.status == Status::Loading);
    playback.set_shuffle(now.shuffle);
    playback.set_suggested(item.suggested);
    show_smart(app);
    playback.set_repeat(match now.repeat {
        Repeat::Off => 0,
        Repeat::All => 1,
        Repeat::One => 2,
    });
    playback.set_context_uri(now.context.uri.as_str().into());
    playback.set_context_kind(now.context.kind.to_lowercase().into());
    playback.set_context_title(now.context.title.as_str().into());
    let changed = old.item.as_ref().map(|old| &old.uri) != now.item.as_ref().map(|new| &new.uri);
    if let Some(item) = old.item.as_ref().filter(|_| here) {
        recap::heard(item, &old.context, heard, changed);
    }
    end_story(&old, &now, position, changed);
    if now.item.is_some() {
        // The last one stays while the bar moves out of the screen.
        playback.set_uri(item.uri.as_str().into());
        playback.set_title(item.title.as_str().into());
        playback.set_artist(item.artist.as_str().into());
        let length = whole().map_or(item.duration_ms, |(.., total)| total as u32);
        playback.set_duration(crate::worker::duration(length).into());
        let told = drama::tells(&now.context.uri, &item.uri);
        playback.set_podcast(told || is_episode(&item.uri));
        playback.set_questions(drama::is_three_detectives(&item.artist));
    } else {
        playback.set_uri(SharedString::default());
        playback.set_open(false);
    }
    let context = now.context.uri != old.context.uri;
    if here && (changed || context) && now.status != Status::Paused && now.item.is_some() {
        pages::played(&now.context, item.cover_url.clone());
    }
    let cover_changed = old.item.and_then(|old| old.cover_url) != item.cover_url;
    if changed && cover_changed {
        with(|state| state.cover = None);
        playback.set_cover(Image::default());
    }
    if cover_changed {
        let ready = with(|state| {
            let url = item.cover_url.as_ref()?;
            let (_, art, file) = state.ready.iter().find(|(known, ..)| known == url)?;
            Some((art.clone(), file.clone()))
        });
        if let Some((art, file)) = ready.flatten() {
            show_cover(app, &item.uri, art, file);
        } else if let Some(url) = item.cover_url {
            with(|state| {
                let worker = &state.controller.worker;
                worker.load_player_cover(item.uri, url);
            });
        }
    }
    if changed {
        // The animation only looks at it later, so it stays until the next one.
        playback.set_backwards(with(|state| state.back) == Some(true));
        playback.set_uri_hash(playback.get_uri_hash().wrapping_add(1));
        show_liked(app);
        tempo::show(app, playback.get_uri().as_str());
        if playback.get_open() {
            if let Some(c) = with(|state| state.controller.clone()) {
                load_extras(&c, app);
            }
        } else if let Some(c) = with(|state| state.controller.clone()) {
            show_lyrics_outside(&c, app);
        }
    }
    // It has come, or the track only started over.
    with(|state| state.back &= state.elsewhere.is_some() && !changed);
    show_sleep(app);
    canvas::set_moving(playback.get_playing());
    show_line(app);
    show_position(app);
    tell_system();
    if changed || now.status == Status::Paused {
        recap::keep();
        save();
    }
}

/// Loads the covers of the tracks around the current one.
fn prepare_covers() {
    // The next ones, and the current one to come back to.
    const AHEAD: usize = 4;
    with(|state| {
        let next = state.next.iter().take(AHEAD).chain(&state.now.item);
        let mut urls: Vec<String> = Vec::new();
        for url in next.filter_map(|item| item.cover_url.clone()) {
            if !urls.contains(&url) && !state.ready.iter().any(|(known, ..)| *known == url) {
                urls.push(url);
            }
        }
        if !urls.is_empty() {
            state.controller.worker.prepare_covers(urls);
        }
    });
}

pub fn cover_ready(url: String, art: Artwork, file: PathBuf) {
    // With what was before, to go back.
    const MOST: usize = 8;
    with(|state| {
        state.ready.retain(|(known, ..)| *known != url);
        state.ready.push_back((url, art, file));
        if state.ready.len() > MOST {
            state.ready.pop_front();
        }
    });
    widgets::publish();
}

/// Shows the cover of the track that plays, once it is loaded.
pub fn show_cover(app: &App, uri: &str, art: Artwork, file: PathBuf) {
    let current = with(|state| {
        let same = state.now.item.as_ref().is_some_and(|item| item.uri == uri);
        if same {
            state.cover = Some(file);
        }
        same
    });
    if current == Some(true) {
        let playback = app.global::<Playback>();
        playback.set_tint(art.tint);
        playback.set_backdrop(Image::from_rgb8(crate::artwork::blurred(&art.pixels)));
        playback.set_cover(Image::from_rgb8(art.pixels));
        tell_system();
    }
}

/// Something else than the player changed how it looks.
pub fn show_again(app: &App) {
    let now = with(|state| Snapshot {
        position_ms: state.position_ms(),
        ..state.now.clone()
    });
    if let Some(now) = now {
        show(app, now);
    }
}

/// The names of some tracks became known.
pub fn details_changed(app: &App) {
    drama::show(app);
    if context_uri().is_some_and(|context| drama::learn(&context)) {
        return show_again(app);
    }
    let now = with(|state| Snapshot {
        position_ms: state.position_ms(),
        ..state.now.clone()
    });
    if let Some(now) = now.filter(|now| {
        now.item
            .as_ref()
            .is_some_and(|item| library::item(&item.uri).is_some_and(|known| known != *item))
    }) {
        show(app, now);
    }
    show_queue(app);
}

pub fn tell_system() {
    with(|state| {
        let now = &state.now;
        if state.elsewhere.is_none() {
            together::tell(now, state.position_ms());
        }
        if state.elsewhere.is_some() && state.along.is_none() {
            platform::set_playback(None);
            return;
        }
        platform::set_playback(now.item.as_ref().map(|item| NowPlaying {
            title: item.title.clone(),
            artist: item.artist.clone(),
            album: item.album.clone(),
            duration_ms: item.duration_ms,
            position_ms: state.position_ms(),
            playing: matches!(now.status, Status::Playing | Status::Loading),
            cover: state.cover.clone(),
        }));
    });
    widgets::publish();
}

fn receive(app: &App, event: Event) {
    match event {
        Event::Changed(now) => {
            let playing = matches!(now.status, Status::Playing | Status::Loading);
            if playing && along().is_some() {
                together::leave(app);
            }
            let shown = with(|state| {
                state.here = (*now).clone();
                // Whatever starts here ends it elsewhere.
                if playing && state.elsewhere.take().is_some() {
                    app.global::<Playback>().set_device(Default::default());
                }
                state.elsewhere.is_none()
            });
            if shown == Some(true) {
                show(app, *now);
            }
        }
        Event::Queue(next, queued) => {
            platform::set_queue(&crate::car::queue(&next));
            with(|state| (state.next, state.queued) = (next, queued));
            prepare_covers();
            show_queue(app);
            mix::follow();
            widgets::publish();
        }
        Event::Tempo(uri, bpm) => tempo::heard(app, uri, bpm),
        Event::Error(e) => {
            crate::look::play(crate::Feel::Fail);
            app.set_message(e.into())
        }
    }
}

/// What played last, to go on after a restart.
#[derive(Serialize, Deserialize)]
struct Saved {
    context: Context,
    items: Vec<Item>,
    position_ms: u32,
    repeat: Repeat,
}

fn path() -> PathBuf {
    platform::settings_path().with_file_name("playback.json")
}

/// Keeps what is playing for the next start.
pub fn save() {
    let there = with(|state| {
        let item = state.now.item.as_ref()?;
        let uri = item.uri.clone();
        Some((state.now.context.uri.clone(), uri, state.position_ms()))
    });
    if let Some(Some((context, uri, position))) = there {
        drama::keep(&context, &uri, position);
        if let Some(app) = with(|state| state.controller.app.upgrade()).flatten() {
            if app.get_open().uri == context.as_str() {
                drama::show(&app);
            }
        }
    }
    let saved = with(|state| {
        state.saved = Instant::now();
        if state.elsewhere.is_some() {
            return None;
        }
        let current = state.now.item.clone()?;
        if is_episode(&current.uri) {
            account::set_position(&current.uri, state.position_ms(), current.duration_ms);
        }
        let next = state.next.iter().take(MAX_SAVED).cloned();
        Some(Saved {
            context: state.now.context.clone(),
            items: std::iter::once(current).chain(next).collect(),
            position_ms: state.position_ms(),
            repeat: state.now.repeat,
        })
    });
    let Some(Some(saved)) = saved else { return };
    let write = || -> std::io::Result<()> {
        let new = path().with_extension("new");
        std::fs::write(&new, serde_json::to_vec(&saved)?)?;
        std::fs::rename(new, path())
    };
    if let Err(e) = write() {
        log::warn!("cannot save what is playing: {e}");
    }
}

fn restore() {
    let saved = std::fs::read(path()).ok();
    let Some(saved) = saved.and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok()) else {
        return;
    };
    send(Command::Restore {
        context: saved.context,
        items: saved.items,
        start: 0,
        position_ms: saved.position_ms,
    });
    // The rest was saved in its shuffled order.
    send(Command::SetRepeat(saved.repeat));
}

fn hooks(app: &App, worker: &Worker, preferences: SharedPreferences) -> Hooks {
    let read = move || {
        let preferences = preferences.lock().unwrap_or_else(PoisonError::into_inner);
        preferences.clone()
    };
    let weak = app.as_weak();
    let (for_files, for_streaming) = (read.clone(), read);
    Hooks {
        connect: worker.connector(),
        open: Arc::new(move |file: &str| match demo_tone(file) {
            Some(tone) => Ok(tone),
            None => platform::open_audio(for_files().output_dir.as_deref(), file).map(Media::File),
        }),
        streaming: Box::new(move || {
            let preferences = for_streaming();
            if platform::on_wifi() {
                preferences.streaming
            } else {
                preferences.mobile
            }
        }),
        event: Box::new(move |event| {
            connect::heard(&event);
            let _ = weak.upgrade_in_event_loop(move |app| receive(&app, event));
        }),
    }
}

/// Files of the demo are named "demo:<number>:<milliseconds>".
fn demo_tone(file: &str) -> Option<Media> {
    let (seed, duration_ms) = file.strip_prefix("demo:")?.split_once(':')?;
    Some(Media::Tone {
        seed: seed.parse().ok()?,
        duration_ms: duration_ms.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_place_in_a_track() {
        assert_eq!(at(0.5, 200_000), 100_000);
        assert_eq!(at(-1.0, 200_000), 0);
        assert_eq!(at(2.0, 200_000), 200_000);
    }

    #[test]
    fn follows_the_words() {
        let line = |start_ms| Line {
            start_ms: Some(start_ms),
            text: String::new(),
        };
        let lines = [line(1000), line(2000)];
        let at = [0, 1000, 1999, 9999].map(|position| line_at(&lines, position));
        assert_eq!(at, [-1, 0, 0, 1]);
        assert_eq!(line_at(&[Line::default()], 5), -1);
    }

    #[test]
    fn reads_the_names_of_tones() {
        assert!(matches!(
            demo_tone("demo:7:2000"),
            Some(Media::Tone {
                seed: 7,
                duration_ms: 2000
            })
        ));
        assert!(demo_tone("Artist/Song.ogg").is_none());
    }
}
