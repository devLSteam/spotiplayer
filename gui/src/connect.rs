//! The other devices of the account. Phones only. Runs in the background, so
//! that others can control the player while the window is not there.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use spotiplayer_core::browse::Kind;
use spotiplayer_core::connect::{self, Ask, Device, Elsewhere, Load, Now, Order, Report};
use spotiplayer_core::uri::LIKED_SONGS;
use spotiplayer_core::youtube;
use spotiplayer_core::{CancellationToken, Client, Details, Job};
use spotiplayer_player::{Command, Context, Engine, Event, Item, Repeat, Snapshot, Status};
use tokio::sync::{mpsc, watch};

use crate::worker::Handle;
use crate::{demo, jam, playback};

/// Between attempts to connect again.
const FIRST_WAIT: Duration = Duration::from_secs(10);
const LONGEST_WAIT: Duration = Duration::from_secs(15 * 60);
/// How far ahead the names of tracks are asked for.
const AHEAD: usize = 20;

struct Link {
    player: watch::Sender<Player>,
    /// While the devices are followed.
    asks: Mutex<Option<(mpsc::UnboundedSender<Ask>, CancellationToken)>>,
}

/// What the player here does.
#[derive(Clone, Default)]
struct Player {
    now: Snapshot,
    next: Vec<Item>,
    queued: usize,
}

static LINK: OnceLock<Link> = OnceLock::new();

fn link() -> &'static Link {
    LINK.get_or_init(|| Link {
        player: watch::channel(Player::default()).0,
        asks: Mutex::default(),
    })
}

/// Takes what the player reports. From any thread.
pub fn heard(event: &Event) {
    link().player.send_modify(|player| match event {
        Event::Changed(now) => player.now = (**now).clone(),
        Event::Queue(next, queued) => {
            player.next = next.iter().take(connect::MAX_NEXT).cloned().collect();
            player.queued = *queued;
        }
        Event::Error(_) | Event::Tempo(..) | Event::Cast(_) | Event::CastVolume(_) => {}
    });
}

/// Whether the player here makes sound, or is about to.
pub fn playing() -> bool {
    let status = link().player.borrow().now.status;
    matches!(status, Status::Playing | Status::Loading)
}

/// What comes at this place of the queue.
pub fn next_uri(index: usize) -> Option<String> {
    let player = link().player.borrow();
    Some(player.next.get(index)?.uri.clone())
}

pub fn ask(ask: Ask) {
    let asks = link().asks.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((asks, _)) = &*asks {
        let _ = asks.send(ask);
    }
}

/// Follows the devices until [`stop`]. Does nothing if it does already.
pub fn start(worker: &Handle, engine: Engine, name: String) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    {
        let mut asks = link().asks.lock().unwrap_or_else(PoisonError::into_inner);
        if asks.is_some() {
            return;
        }
        *asks = Some((sender, cancel.clone()));
    }
    let worker = worker.clone();
    worker.clone().spawn(async move {
        tokio::select! {
            () = cancel.cancelled() => {}
            () = async {
                if demo::active() {
                    pretend(&worker, &engine, receiver).await;
                } else {
                    follow(&worker, &engine, &name, receiver).await;
                }
            } => {}
        }
    });
}

/// After signing out.
pub fn stop() {
    let mut asks = link().asks.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, cancel)) = asks.take() {
        cancel.cancel();
    }
}

async fn follow(
    worker: &Handle,
    engine: &Engine,
    name: &str,
    mut asks: mpsc::UnboundedReceiver<Ask>,
) {
    let mut wait = FIRST_WAIT;
    loop {
        let client = match worker.client().await {
            Ok(client) => client,
            Err(e) => {
                log::warn!("no connection for the devices: {e}");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(LONGEST_WAIT);
                continue;
            }
        };
        let (orders, waiting) = mpsc::unbounded_channel();
        let report = |report| match report {
            Report::Devices(devices, elsewhere) => show(worker, &client, devices, elsewhere),
            Report::Order(order) => drop(orders.send(order)),
            Report::TakenOver => engine.send(Command::Pause),
            Report::Jam(news) => jam::heard(worker, news),
        };
        // Tells only what others can play, too.
        let (now, seen) = watch::channel(Now::default());
        let begun = tokio::time::Instant::now();
        let ended = tokio::select! {
            ended = client.follow_devices(name, seen, &mut asks, report) => ended,
            () = perform(&client, engine, waiting) => Ok(()),
            () = watch_player(&client, engine, &now) => Ok(()),
        };
        if let Err(e) = ended {
            log::warn!("lost sight of the devices: {e}");
        }
        show(worker, &client, Vec::new(), None);
        if begun.elapsed() > LONGEST_WAIT {
            wait = FIRST_WAIT;
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(LONGEST_WAIT);
        if client.is_connected() {
            // Devices can be followed only once for each connection.
            worker.disconnect().await;
        }
    }
}

/// Tells the others again, as something besides the player has changed.
pub fn tell_again() {
    link().player.send_modify(|_| {});
}

/// Passes on what the player does, and finds out the names of tracks that
/// came from another device.
async fn watch_player(client: &Client, engine: &Engine, now: &watch::Sender<Now>) {
    let mut player = link().player.subscribe();
    let mut asked = HashSet::new();
    loop {
        let current = player.borrow_and_update().clone();
        let told = to_now(&current);
        let other = |item: &Item| youtube::is(&item.uri);
        let silent = current.now.item.as_ref().is_some_and(other);
        now.send_if_modified(|now| {
            // What Spotify knows of has ended.
            if silent && now.playing {
                now.playing = false;
                return true;
            }
            let new = !told.uri.is_empty() && *now != told;
            if new {
                *now = told;
            }
            new
        });
        let items = current.now.item.iter();
        let items = items.chain(current.next.iter().take(AHEAD));
        let unknown: Vec<String> = items
            .filter(|item| item.title.is_empty() && asked.insert(item.uri.clone()))
            .map(|item| item.uri.clone())
            .collect();
        if !unknown.is_empty() {
            let known = describe(client, &unknown).await;
            engine.send(Command::Describe(known));
        }
        if player.changed().await.is_err() {
            return;
        }
    }
}

fn to_now(player: &Player) -> Now {
    let now = &player.now;
    let item = now.item.clone().unwrap_or_default();
    if youtube::is(&item.uri) || now.context.is_clip() {
        // None of Spotify's business.
        return Now::default();
    }
    Now {
        uri: item.uri,
        context: if is_public(&now.context.uri) {
            now.context.uri.clone()
        } else {
            String::new()
        },
        playing: matches!(now.status, Status::Playing | Status::Loading),
        position_ms: now.position_ms,
        duration_ms: item.duration_ms,
        shuffle: now.shuffle,
        repeat_all: now.repeat == Repeat::All,
        repeat_one: now.repeat == Repeat::One,
        next: player
            .next
            .iter()
            .map(|item| item.uri.clone())
            .filter(|uri| !youtube::is(uri))
            .collect(),
        queued: player.queued,
        private: crate::private::active(),
    }
}

/// Whether other apps know this list, unlike those that were put together
/// here.
fn is_public(uri: &str) -> bool {
    uri == LIKED_SONGS
        || (!youtube::is(uri) && uri.split(':').count() == 3 && Kind::of(uri).is_some())
}

/// What is playing here, for another device to go on with.
fn to_load(now: &Now) -> Load {
    let context = Some(now.context.clone()).filter(|uri| !uri.is_empty());
    Load {
        tracks: match context {
            Some(_) => Vec::new(),
            None => std::iter::once(&now.uri)
                .chain(&now.next)
                .cloned()
                .collect(),
        },
        context,
        track: Some(now.uri.clone()),
        index: None,
        position_ms: now.position_ms,
        paused: !now.playing,
        shuffle: Some(now.shuffle),
        repeat_all: Some(now.repeat_all),
        repeat_one: Some(now.repeat_one),
        queue: Vec::new(),
    }
}

/// A list the user picked, for another device.
pub fn load_of(context: &Context, items: &[Item], start: Option<usize>, position_ms: u32) -> Load {
    const MOST: usize = 100;
    let start_uri = start.and_then(|start| items.get(start));
    let public = is_public(&context.uri);
    let from = start.unwrap_or(0).min(items.len());
    Load {
        context: public.then(|| context.uri.clone()),
        tracks: if public {
            Vec::new()
        } else {
            let tracks = items[from..].iter().take(MOST);
            tracks.map(|item| item.uri.clone()).collect()
        },
        track: start_uri.map(|item| item.uri.clone()),
        position_ms,
        ..Default::default()
    }
}

/// Moves the music to another device, or here.
pub fn move_to(device: &Device, elsewhere: bool) {
    let now = to_now(&link().player.borrow());
    if !device.this && !elsewhere && !now.playing && !now.uri.is_empty() {
        // Spotify does not know about what only waits here.
        let load = Load {
            paused: false,
            ..to_load(&now)
        };
        ask(Ask::Order(device.id.clone(), Order::Load(load)));
    } else {
        ask(Ask::Transfer(device.id.clone()));
    }
}

fn show(worker: &Handle, client: &Client, devices: Vec<Device>, elsewhere: Option<Elsewhere>) {
    let (worker, client) = (worker.clone(), client.clone());
    worker.clone().spawn(async move {
        let mut elsewhere = elsewhere;
        if let Some(playing) = elsewhere
            .as_mut()
            .filter(|playing| playing.title.is_empty())
        {
            let known = playback::remote_item(&playing.uri);
            let known = match known {
                Some(known) => Some(known),
                None => describe(&client, std::slice::from_ref(&playing.uri))
                    .await
                    .pop(),
            };
            if let Some(known) = known {
                playing.title = known.title;
                playing.artist = known.artist;
                playing.cover_url = known.cover_url;
            }
        }
        let next = match &elsewhere {
            Some(playing) if jam::is_running() => {
                let next = describe_next(&client, &playing.next).await;
                Some((next, playing.queued))
            }
            _ => None,
        };
        worker.show(move |app| playback::show_devices(app, devices, elsewhere, next));
    });
}

/// The queue of another device. What was known before is not asked for again.
async fn describe_next(client: &Client, uris: &[String]) -> Vec<Item> {
    static KNOWN: Mutex<Vec<Item>> = Mutex::new(Vec::new());
    let uris = &uris[..uris.len().min(AHEAD)];
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let is_new = |uri: &&String| !known.iter().any(|item| item.uri == **uri);
    let new: Vec<String> = uris.iter().filter(is_new).cloned().collect();
    if !new.is_empty() {
        known.extend(describe(client, &new).await);
    }
    let find = |uri: &String| known.iter().find(|item| item.uri == *uri).cloned();
    let next: Vec<Item> = uris.iter().filter_map(find).collect();
    KNOWN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone_from(&next);
    next
}

pub fn to_item(uri: String, details: Option<Details>) -> Item {
    let Some(details) = details else {
        return Item {
            uri,
            title: "Unknown".into(),
            ..Default::default()
        };
    };
    Item {
        suggested: false,
        spoken: false,
        uri,
        title: details.known.title,
        artist: details.known.artist,
        album: details.known.album,
        cover_url: details.cover_url,
        duration_ms: details.duration_ms,
        file: None,
    }
}

async fn describe(client: &Client, uris: &[String]) -> Vec<Item> {
    let jobs = uris.iter().filter_map(|uri| Job::of(uri).ok());
    let jobs: Vec<Job> = jobs.collect();
    match client.details(&jobs).await {
        Ok(details) => jobs
            .iter()
            .zip(details)
            .map(|(job, details)| to_item(job.uri.to_uri(), details))
            .collect(),
        Err(e) => {
            log::warn!("no names for tracks from another device: {e}");
            Vec::new()
        }
    }
}

/// Does what other devices want, one after the other.
async fn perform(client: &Client, engine: &Engine, mut orders: mpsc::UnboundedReceiver<Order>) {
    while let Some(order) = orders.recv().await {
        let repeat = |all: Option<bool>, one: Option<bool>| {
            let repeat = link().player.borrow().now.repeat;
            let command = Command::SetRepeat(merge(repeat, all, one));
            engine.send(command);
        };
        if let Order::Load(load) = &order {
            // A Jam may only confirm what plays already.
            let current = link().player.borrow().now.item.clone();
            let further = load.context.is_none() && load.tracks.is_empty();
            if further && current.map(|item| item.uri) == load.track {
                continue;
            }
        }
        let held = jam::holds(&order);
        match order {
            Order::Resume if held => {}
            Order::Resume => engine.send(Command::Play),
            Order::Pause => engine.send(Command::Pause),
            Order::Next => engine.send(Command::Next),
            Order::Previous => engine.send(Command::Previous),
            Order::Seek(position) => engine.send(Command::Seek(position)),
            Order::Shuffle(on) => engine.send(Command::SetShuffle(on)),
            Order::RepeatAll(on) => repeat(Some(on), None),
            Order::RepeatOne(on) => repeat(None, Some(on)),
            Order::Enqueue(uri) => {
                engine.send(Command::Enqueue(describe(client, &[uri]).await));
            }
            Order::Queue(next, queued) => engine.send(Command::Arrange {
                next,
                queued,
                among: connect::MAX_NEXT,
            }),
            Order::Load(load) if load.context.is_none() && load.tracks.is_empty() => {
                // Something further down the current list.
                let next = link().player.borrow().next.clone();
                let index = next
                    .iter()
                    .position(|item| Some(&item.uri) == load.track.as_ref());
                match (index, load.track) {
                    (Some(index), _) => {
                        engine.send(Command::JumpTo(index));
                        if held {
                            engine.send(Command::Pause);
                        }
                    }
                    (None, Some(track)) => {
                        let load = Load {
                            tracks: vec![track],
                            paused: held,
                            ..Default::default()
                        };
                        open(client, engine, load).await;
                    }
                    (None, None) => {}
                }
            }
            Order::Load(load) => {
                let (all, one) = (load.repeat_all, load.repeat_one);
                let paused = load.paused || held;
                open(client, engine, Load { paused, ..load }).await;
                if all.is_some() || one.is_some() {
                    repeat(all.or(Some(false)), one.or(Some(false)));
                }
            }
        }
    }
}

fn merge(repeat: Repeat, all: Option<bool>, one: Option<bool>) -> Repeat {
    match (repeat, all, one) {
        (_, _, Some(true)) => Repeat::One,
        (_, Some(true), _) => Repeat::All,
        (Repeat::One, _, None) => Repeat::One,
        (Repeat::All, None, _) => Repeat::All,
        // Spotify's apps turn "one" off when they go on to "all" or "off".
        _ => Repeat::Off,
    }
}

async fn open(client: &Client, engine: &Engine, load: Load) {
    let mut context = Context::default();
    let mut uris = load.tracks;
    if let Some(uri) = &load.context {
        match client.resolve(uri, false).await {
            Ok(list) => {
                context = Context {
                    uri: list.uri,
                    kind: list.kind.into(),
                    title: list.title,
                };
                uris = list.jobs.iter().map(|job| job.uri.to_uri()).collect();
            }
            // Such as a station; what was sent along has to do.
            Err(e) => log::info!("cannot open {uri}: {e}"),
        }
    }
    let Some(start) = begin(&mut uris, load.track, load.index) else {
        return;
    };
    let mut items: Vec<Item> = uris
        .iter()
        .map(|uri| Item {
            uri: uri.clone(),
            ..Default::default()
        })
        .collect();
    // The rest follows when it is needed.
    if let Some(known) = describe(client, &uris[start..=start]).await.pop() {
        items[start] = known;
    }
    engine.send(if load.paused {
        Command::Restore {
            context,
            items,
            start,
            position_ms: load.position_ms,
        }
    } else {
        Command::Open {
            context,
            items,
            start: Some(start),
            position_ms: load.position_ms,
        }
    });
    if let Some(shuffle) = load.shuffle {
        engine.send(Command::SetShuffle(shuffle));
    }
    if !load.queue.is_empty() {
        engine.send(Command::Enqueue(describe(client, &load.queue).await));
    }
}

/// Where to begin in the list. A track that is not in it goes first.
fn begin(uris: &mut Vec<String>, track: Option<String>, index: Option<usize>) -> Option<usize> {
    if let Some(track) = track {
        // The same track may be there twice.
        if let Some(index) = index.filter(|index| uris.get(*index) == Some(&track)) {
            return Some(index);
        }
        return Some(
            uris.iter()
                .position(|uri| *uri == track)
                .unwrap_or_else(|| {
                    uris.insert(0, track);
                    0
                }),
        );
    }
    let index = index.unwrap_or(0);
    (!uris.is_empty()).then(|| index.min(uris.len() - 1))
}

/// Devices for the demo.
async fn pretend(worker: &Handle, engine: &Engine, mut asks: mpsc::UnboundedReceiver<Ask>) {
    use connect::Kind as Type;
    let names = [
        ("this", crate::platform::THIS_DEVICE, Type::Phone),
        ("laptop", "Example Laptop", Type::Computer),
        ("kitchen", "Kitchen speaker", Type::Speaker),
        ("tv", "Living room TV", Type::Tv),
    ];
    let mut playing: Option<Elsewhere> = None;
    let mut volume = 0.4;
    loop {
        let active = playing.as_ref().map_or("this", |playing| &playing.device);
        let devices = names.map(|(id, name, kind)| Device {
            id: id.into(),
            name: name.into(),
            kind,
            active: id == active,
            this: id == "this",
            volume: (id != "this").then_some(volume),
        });
        let elsewhere = playing.clone();
        worker.show(move |app| playback::show_devices(app, devices.into(), elsewhere, None));
        let Some(ask) = asks.recv().await else { return };
        tokio::time::sleep(Duration::from_millis(200)).await;
        let current = link().player.borrow().now.clone();
        let item = current.item.clone().unwrap_or_default();
        let (device, order) = match ask {
            Ask::Transfer(device) if device == "this" => {
                if let Some(playing) = playing.take() {
                    engine.send(Command::Seek(playing.position_ms));
                    engine.send(Command::Play);
                }
                continue;
            }
            Ask::Volume(_, new) => {
                volume = new;
                continue;
            }
            Ask::Transfer(device) => (device, None),
            Ask::Order(device, order) => (device, Some(order)),
        };
        let now = playing.get_or_insert_with(|| Elsewhere {
            context: current.context.uri.clone(),
            uri: item.uri,
            title: item.title,
            artist: item.artist,
            cover_url: item.cover_url,
            playing: true,
            position_ms: current.position_ms,
            duration_ms: item.duration_ms,
            shuffle: current.shuffle,
            ..Default::default()
        });
        now.device = device;
        match order {
            Some(Order::Pause) => now.playing = false,
            Some(Order::Resume) => now.playing = true,
            Some(Order::Seek(to)) => now.position_ms = to,
            Some(Order::Shuffle(on)) => now.shuffle = on,
            Some(Order::RepeatAll(on)) => now.repeat_all = on,
            Some(Order::RepeatOne(on)) => now.repeat_one = on,
            _ => {}
        }
        engine.send(Command::Pause);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_where_to_begin() {
        let list = || vec!["a".to_string(), "b".into(), "a".into()];
        let at = |track: Option<&str>, index| {
            let mut uris = list();
            (begin(&mut uris, track.map(Into::into), index), uris.len())
        };
        assert_eq!(at(Some("a"), Some(2)), (Some(2), 3));
        assert_eq!(at(Some("b"), Some(0)), (Some(1), 3));
        assert_eq!(at(Some("x"), None), (Some(0), 4));
        assert_eq!(at(None, Some(9)), (Some(2), 3));
        assert_eq!(begin(&mut Vec::new(), None, None), None);
    }

    #[test]
    fn repeats_as_told() {
        assert_eq!(merge(Repeat::Off, Some(true), None), Repeat::All);
        assert_eq!(merge(Repeat::All, None, Some(true)), Repeat::One);
        assert_eq!(merge(Repeat::One, None, Some(false)), Repeat::Off);
        assert_eq!(merge(Repeat::All, None, Some(false)), Repeat::All);
        assert_eq!(merge(Repeat::All, Some(false), Some(false)), Repeat::Off);
    }

    #[test]
    fn only_sends_lists_that_others_know() {
        assert!(is_public("spotify:album:4aawyAB9vmqN3uQ7FjRGTy"));
        assert!(is_public(LIKED_SONGS));
        assert!(!is_public("spotify:artist:4aawyAB9vmqN3uQ7FjRGTy:top"));
        assert!(!is_public("spotify:search:words"));
        let item = |uri: &str| Item {
            uri: uri.into(),
            ..Default::default()
        };
        let items = [item("a"), item("b"), item("c")];
        let own = Context {
            uri: "spotify:search:words".into(),
            ..Default::default()
        };
        let load = load_of(&own, &items, Some(1), 0);
        assert_eq!((load.context, load.tracks.len()), (None, 2));
        assert_eq!(load.track.as_deref(), Some("b"));
    }
}
