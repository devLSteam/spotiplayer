//! Connects the player with the window and the system. UI thread only, except
//! for the hooks at the end.

mod about;
mod callbacks;
mod casts;
mod cover;
mod devices;
mod facts;
mod lyrics;
mod saved;
mod shuffle;
mod sleep;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Image, ModelRc, SharedString};
use spotiplayer_core::browse::{Entry, Kind};
use spotiplayer_core::connect::{Device, Elsewhere};
use spotiplayer_core::local::is_local;
use spotiplayer_core::studio::Studio;
use spotiplayer_core::{youtube, CancellationToken, Line};
use spotiplayer_player::{
    Command, Context, Engine, Event, Gains, Hooks, Item, Media, Mix, Repeat, Snapshot, Status,
    Streaming, Wanted, Watch,
};

use crate::artwork::Artwork;
use crate::covers::{EntryModel, Row};
use crate::platform::{NowPlaying, Remote};
use crate::worker::Worker;
use crate::{
    account, canvas, connect, covers, drama, jam, library, local, mix, pages, party, platform,
    recap, scrobble, tempo, together, widgets, wishes, App, Controller, Playback,
};

pub use about::{find_tempo, MONTH as LYRICS_STAY};
pub use casts::Row as CastRow;
pub use cover::{cover_ready, show_again, show_cover};
pub use devices::{
    along, device_volume, far_uri, follow_devices, forget_devices, host, pick_device, play_alone,
    remote_item, set_device_volume, show_along, show_devices, shows_playing,
};
pub use facts::facts;
pub use lyrics::{line_at, show_lyrics_outside, shown as shown_words};
pub use saved::save;
pub use shuffle::{is_smart, modes};
pub use sleep::{plays_elsewhere, sleep, sleep_at_end, tells_story};

use about::load_extras;
use cover::prepare_covers;
use devices::send_on;
use lyrics::show_line;
use saved::restore;
use shuffle::{mix_into, show_smart};
use sleep::show_sleep;

/// How much of the queue is shown.
const MAX_SHOWN: usize = 50;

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
    /// Devices in the network that were found, and the one that plays.
    casts: Vec<spotiplayer_player::cast::Target>,
    cast: Option<casts::Cast>,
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
    /// The track whose words were asked for, and how many of its lines have
    /// real times.
    words_of: String,
    timed: Option<usize>,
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

/// The address of the cover of the song.
pub fn cover_url() -> String {
    let url = with(|state| state.now.item.as_ref()?.cover_url.clone());
    url.flatten().unwrap_or_default()
}

/// What plays, where it is, what comes next and how much of that was queued.
/// Nothing comes next if another device plays, as only that one knows.
pub fn stage() -> Option<(Snapshot, u32, Vec<Item>, usize)> {
    with(|state| {
        let (next, queued) = match state.elsewhere {
            None => (state.next.clone(), state.queued),
            Some(_) => Default::default(),
        };
        (state.now.clone(), state.position_ms(), next, queued)
    })
}

/// Plays a part of a song in between. Returns false where that would disturb
/// others or another device plays.
pub fn play_clip(item: Item, from_ms: u32) -> bool {
    if sleep::plays_elsewhere()
        || casts::is_casting()
        || along().is_some()
        || jam::is_running()
        || crate::together::is_hosting()
    {
        return false;
    }
    save();
    with(|state| state.engine.send(Command::Clip(item, from_ms)));
    true
}

pub fn seek_clip(to_ms: u32) {
    with(|state| state.engine.send(Command::Seek(to_ms)));
}

pub fn end_clip() {
    with(|state| state.engine.send(Command::EndClip));
}

/// While this plays as a clip: whether it is heard already, and where it is.
pub fn clip(uri: &str) -> Option<(bool, u32)> {
    let late = lyrics::late_ms();
    with(|state| {
        let playing = state.now.status == Status::Playing;
        let heard = state.position_ms().saturating_add_signed(-late);
        let this = state.now.item.as_ref().is_some_and(|item| item.uri == uri);
        (this && state.now.context.is_clip()).then_some((playing, heard))
    })
    .flatten()
}

/// Where the song is.
pub fn position_ms() -> u32 {
    with(|state| state.position_ms()).unwrap_or_default()
}

pub fn set_desk(desk: spotiplayer_core::desk::Desk) {
    with(|state| state.engine.set_desk(desk));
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
        casts: Vec::new(),
        cast: None,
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
        words_of: String::new(),
        timed: None,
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
    callbacks::connect(app, controller);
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

/// What plays and what follows, unless a clip does.
pub fn around(count: usize) -> Option<Vec<Item>> {
    with(|state| {
        let songs = state.now.item.iter().chain(&state.next);
        let songs = songs.take(count).cloned().collect();
        (!state.now.context.is_clip()).then_some(songs)
    })
    .flatten()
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

/// Plays a collection, with its first song from this place.
pub fn play_from(id: i32, position_ms: u32) {
    if let Some((context, items)) = library::items(id) {
        let items = items.into_iter().map(|(_, item)| item).collect();
        play_at(context, items, Some(0), Some(position_ms));
    }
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

/// The user wants to hear files that are not there.
fn tell_missing() {
    let app = with(|state| state.controller.app.upgrade()).flatten();
    if let Some(app) = app {
        let text = "Not in your folder for local files. Choose it in Settings under Playback";
        app.set_message(text.into());
    }
}

pub fn play(context: Context, items: Vec<Item>, start: Option<usize>) {
    play_at(context, items, start, None);
}

/// From a certain place in the first one, or where the user stopped.
fn play_at(context: Context, items: Vec<Item>, start: Option<usize>, from: Option<u32>) {
    // What the user picked plays in any case.
    let (mut items, mut start) = (items, start);
    let picked = match start.and_then(|start| items.get(start)) {
        Some(item) => std::slice::from_ref(item),
        None => &items,
    };
    if !picked.is_empty() && picked.iter().all(|item| local::is_missing(&item.uri)) {
        return tell_missing();
    }
    // The place of what played until now.
    save();
    let avoids = |item: &Item| wishes::avoids(item) || local::is_missing(&item.uri);
    if items.len() > 1 && items.iter().any(avoids) {
        let before = items.iter().take(start.unwrap_or(0));
        let gone = before.filter(|item| avoids(item)).count();
        let mut index = 0;
        items.retain(|item| {
            index += 1;
            start == Some(index - 1) || !avoids(item)
        });
        start = start.map(|start| start - gone);
    }
    if items.is_empty() {
        return;
    }
    crate::usage::used(match items[start.unwrap_or(0)].uri.as_str() {
        uri if is_episode(uri) => "podcasts",
        _ => "music",
    });
    // Episodes and dramas go on where the user stopped.
    let position_ms = match drama::open(&context, &mut items, start) {
        Some((part, position_ms)) => {
            crate::usage::used("dramas");
            start = Some(part);
            position_ms
        }
        None => {
            drama::music_again();
            from.unwrap_or_else(|| account::position(&items[start.unwrap_or(0)].uri))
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

fn is_playing() -> bool {
    with(|state| matches!(state.now.status, Status::Playing | Status::Loading)) == Some(true)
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
        let counts = counts && !state.now.context.is_clip();
        let item = state.now.item.clone().filter(|_| counts);
        item.map(|item| (item, state.now.context.clone(), ms))
    });
    if let Some((item, context, ms)) = heard.flatten() {
        recap::heard(&item, &context, ms, false);
        scrobble::heard(&item, &context, ms, false);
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
    // Clips are not what the user listens to.
    let clip = now.context.is_clip();
    let counted = here && !old.context.is_clip();
    if let Some(item) = old.item.as_ref().filter(|_| counted) {
        recap::heard(item, &old.context, heard, changed);
        scrobble::heard(item, &old.context, heard, changed);
    }
    if let Some(item) = now.item.as_ref().filter(|_| here && !clip) {
        if now.status == Status::Playing {
            scrobble::playing(item, &now.context);
        }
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
        playback.set_likable(!told && Kind::of(&item.uri) == Some(Kind::Track));
        playback.set_questions(drama::is_three_detectives(&item.artist));
    } else {
        playback.set_uri(SharedString::default());
        playback.set_open(false);
    }
    let context = now.context.uri != old.context.uri;
    if here && !clip && (changed || context) && now.status != Status::Paused && now.item.is_some() {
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
            Some((url.clone(), art.clone(), file.clone()))
        });
        if let Some((url, art, file)) = ready.flatten() {
            show_cover(app, &url, art, file);
        } else if let Some(url) = item.cover_url {
            with(|state| {
                let worker = &state.controller.worker;
                worker.load_player_cover(url);
            });
        }
    }
    if changed {
        // The animation only looks at it later, so it stays until the next one.
        playback.set_backwards(with(|state| state.back) == Some(true));
        playback.set_uri_hash(playback.get_uri_hash().wrapping_add(1));
        platform::tidy_soon();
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
    party::follow();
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
                let back = playing && state.elsewhere.take().is_some();
                (state.elsewhere.is_none(), back)
            });
            let (shown, back) = shown.unzip();
            if back == Some(true) {
                casts::show_name(app);
            }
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
            party::follow();
            widgets::publish();
        }
        Event::Cast(target) => casts::changed(app, target),
        Event::CastVolume(volume) => casts::heard_volume(app, volume),
        Event::Tempo(uri, bpm) => tempo::heard(app, uri, bpm),
        Event::Error(e) => {
            crate::look::play(crate::Feel::Fail);
            app.set_message(e.into())
        }
    }
}

fn hooks(app: &App, worker: &Worker, preferences: SharedPreferences) -> Hooks {
    let read = move || {
        let preferences = preferences.lock().unwrap_or_else(PoisonError::into_inner);
        preferences.clone()
    };
    let weak = app.as_weak();
    let (for_files, for_casts, for_streaming) = (read.clone(), read.clone(), read);
    Hooks {
        connect: worker.connector(),
        open: Arc::new(move |file: &str, wanted: Wanted| match demo_tone(file) {
            Some(tone) => Ok(tone),
            None if youtube::is(file) => open_from_youtube(file, wanted),
            None if is_local(file) => local::open(file).map(Media::File),
            None => platform::open_audio(for_files().output_dir.as_deref(), file).map(Media::File),
        }),
        lend: Arc::new(move |uri, wanted| match youtube::is(uri) {
            true => youtube_file(uri, wanted),
            false => local::open_own(uri, for_casts().output_dir.as_deref()),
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

/// Songs of YouTube Music, which are played again more often than not.
pub fn youtube_folder() -> std::path::PathBuf {
    platform::cache_dir().with_file_name("youtube")
}

fn open_from_youtube(uri: &str, wanted: Wanted) -> std::io::Result<Media> {
    youtube_file(uri, wanted).map(Media::File)
}

fn youtube_file(uri: &str, wanted: Wanted) -> std::io::Result<std::fs::File> {
    let id = youtube::track_id(uri).unwrap_or_default();
    youtube::open(id, &youtube_folder(), wanted).map_err(|e| {
        let kind = match youtube::is_blocked(&e) {
            true => spotiplayer_player::BLOCKED,
            false => std::io::ErrorKind::Other,
        };
        std::io::Error::new(kind, e.to_string())
    })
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
