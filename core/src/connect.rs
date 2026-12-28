//! Spotify Connect: the other devices of the account, and this one among
//! them. Everything arrives over one connection that Spotify pushes to, so
//! nothing is ever polled.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use librespot_core::dealer::manager::Reply;
use librespot_core::dealer::protocol::{Command, Message, PayloadValue};
use librespot_core::{Session, SpotifyId, SpotifyUri};
use librespot_protocol::connect::{
    Capabilities, Cluster, ClusterUpdate, Device as ProtoDevice, DeviceInfo, MemberType,
    PutStateReason, PutStateRequest,
};
use librespot_protocol::context::Context as ProtoContext;
use librespot_protocol::context_track::ContextTrack;
use librespot_protocol::devices::DeviceType;
use librespot_protocol::player::{
    ContextIndex, ContextPlayerOptions, PlayOrigin, PlayerState, ProvidedTrack, Restrictions,
    Suppressions,
};
use librespot_protocol::transfer_state::TransferState;
use protobuf::{EnumOrUnknown, Message as _, MessageField};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};

use crate::jam::{Jam, News};
use crate::{Client, Error, Result};

/// Several changes at once are told as one.
const GATHER: Duration = Duration::from_millis(250);
/// After this device starts to play, news about others may still be old.
const SETTLE: Duration = Duration::from_secs(5);
/// So much of what comes next is told to others.
pub const MAX_NEXT: usize = 50;
/// The loudest for Spotify.
const FULL: u32 = 65_535;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    Computer,
    Phone,
    Tv,
    #[default]
    Speaker,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// Plays, or did last.
    pub active: bool,
    /// The one this runs on.
    pub this: bool,
    /// From 0 to 1, if it can be set from here.
    pub volume: Option<f32>,
}

/// What another device plays.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Elsewhere {
    pub device: String,
    pub context: String,
    pub uri: String,
    /// Empty if Spotify did not send it.
    pub title: String,
    pub artist: String,
    pub cover_url: Option<String>,
    pub playing: bool,
    pub position_ms: u32,
    pub duration_ms: u32,
    pub shuffle: bool,
    pub repeat_all: bool,
    pub repeat_one: bool,
    pub next: Vec<String>,
    /// So many of `next` were queued by the user.
    pub queued: usize,
}

/// What this device plays, for the others.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Now {
    pub uri: String,
    pub context: String,
    pub playing: bool,
    pub position_ms: u32,
    pub duration_ms: u32,
    pub shuffle: bool,
    pub repeat_all: bool,
    pub repeat_one: bool,
    pub next: Vec<String>,
    /// So many of `next` were queued by the user.
    pub queued: usize,
    /// Nobody else is to see this.
    pub private: bool,
}

/// Something to play, for this device or another.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Load {
    pub context: Option<String>,
    /// If there is no context, or to go without looking it up.
    pub tracks: Vec<String>,
    pub track: Option<String>,
    pub index: Option<usize>,
    pub position_ms: u32,
    pub paused: bool,
    pub shuffle: Option<bool>,
    pub repeat_all: Option<bool>,
    pub repeat_one: Option<bool>,
    pub queue: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Order {
    Load(Load),
    Resume,
    Pause,
    Next,
    Previous,
    Seek(u32),
    Shuffle(bool),
    RepeatAll(bool),
    RepeatOne(bool),
    Enqueue(String),
    /// Puts these in place of the first [`MAX_NEXT`] that come next. So many
    /// of them were queued by a user.
    Queue(Vec<String>, usize),
}

#[derive(Clone, Debug)]
pub enum Report {
    Devices(Vec<Device>, Option<Elsewhere>),
    /// Another device wants this from the player here.
    Order(Order),
    /// Another device took over.
    TakenOver,
    Jam(News),
}

#[derive(Clone, Debug)]
pub enum Ask {
    /// Moves what is playing to the device with this id.
    Transfer(String),
    /// For the device with this id.
    Order(String, Order),
    /// From 0 to 1, for the device with this id.
    Volume(String, f32),
}

/// Jams control the devices of their members from ones with such ids.
const JAM_DEVICE: &str = "social-connect-";

impl Client {
    pub fn device_id(&self) -> &str {
        self.session.device_id()
    }

    /// Shows this device to the others and follows them until the connection
    /// ends. Only once for each connection.
    pub async fn follow_devices(
        &self,
        name: &str,
        mut now: watch::Receiver<Now>,
        asks: &mut mpsc::UnboundedReceiver<Ask>,
        report: impl Fn(Report) + Send,
    ) -> Result<()> {
        let session = &self.session;
        let dealer = session.dealer();
        let id = |message: Message| {
            let id = message.headers.get("Spotify-Connection-Id").cloned();
            id.ok_or_else(|| librespot_core::Error::unavailable("no connection id"))
        };
        let mut connections = dealer
            .listen_for("hm://pusher/v1/connections/", id)
            .map_err(failed)?;
        let mut clusters = dealer
            .listen_for("hm://connect-state/v1/cluster", |message| {
                Message::from_raw::<ClusterUpdate>(message)
            })
            .map_err(failed)?;
        let mut commands = dealer
            .handle_for("hm://connect-state/v1/player/command")
            .map_err(failed)?;
        // The address comes in both ways.
        let mut jams = dealer
            .listen_for("social-connect/v2/session_update", Ok)
            .map_err(failed)?;
        let mut more_jams = dealer
            .listen_for("hm://social-connect/v2/session_update", Ok)
            .map_err(failed)?;
        // Only after all of these, so that nothing is missed.
        dealer.start().await.map_err(failed)?;

        let mut this = This::new(session, name);
        let mut check = tokio::time::interval(Duration::from_secs(60));
        loop {
            let cluster = tokio::select! {
                id = connections.next() => {
                    let Some(id) = id else { break };
                    session.set_connection_id(&id.map_err(failed)?);
                    let cluster = this.send(session, PutStateReason::NEW_DEVICE).await?;
                    // A Jam may have gone on without this app.
                    match self.jam().await {
                        Ok(jam) => {
                            this.join(session, jam.as_ref());
                            report(Report::Jam(News::Now(jam.map(Box::new))));
                        }
                        Err(e) => log::warn!("cannot ask for the Jam: {e}"),
                    }
                    cluster
                }
                update = clusters.next() => match update {
                    Some(Ok(mut update)) => update.cluster.take(),
                    Some(Err(e)) => {
                        log::warn!("unreadable news about devices: {e}");
                        None
                    }
                    None => break,
                },
                update = jams.next() => {
                    let Some(update) = update else { break };
                    this.hear(session, update, &report);
                    None
                }
                update = more_jams.next() => {
                    let Some(update) = update else { break };
                    this.hear(session, update, &report);
                    None
                }
                command = commands.next() => {
                    let Some((request, reply)) = command else { break };
                    this.request.last_command_message_id = request.message_id;
                    this.request.last_command_sent_by_device_id = request.sent_by_device_id;
                    let orders = orders(request.command, session.time_delta());
                    let known = !orders.is_empty();
                    let _ = reply.send(if known { Reply::Success } else { Reply::Failure });
                    if matches!(orders.first(), Some(Order::Load(_))) {
                        // The answer to the next state must not end it again.
                        this.activate();
                    }
                    orders.into_iter().for_each(|order| report(Report::Order(order)));
                    None
                }
                changed = now.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    tokio::time::sleep(GATHER).await;
                    let now = now.borrow_and_update().clone();
                    if now.playing {
                        this.activate();
                    }
                    if !this.request.is_active || session.connection_id().is_empty() {
                        continue;
                    }
                    this.show(&now, server_time(session));
                    match this.send(session, PutStateReason::PLAYER_STATE_CHANGED).await {
                        Ok(cluster) => cluster,
                        Err(e) => {
                            log::warn!("cannot tell what is playing: {e}");
                            None
                        }
                    }
                }
                ask = asks.recv() => {
                    let Some(ask) = ask else { break };
                    if let Err(e) = self.tell(ask).await {
                        log::warn!("the device did not listen: {e}");
                    }
                    None
                }
                _ = check.tick() => {
                    if session.is_invalid() {
                        break;
                    }
                    None
                }
            };
            let Some(cluster) = cluster else { continue };
            if this.lost(&cluster.active_device_id) {
                report(Report::TakenOver);
                if let Err(e) = session.spclient().put_connect_state_inactive(false).await {
                    log::warn!("cannot tell that nothing plays here: {e}");
                }
            }
            let (devices, elsewhere) = view(&cluster, session.device_id(), server_time(session));
            report(Report::Devices(devices, elsewhere));
        }
        dealer.close().await;
        Ok(())
    }

    async fn tell(&self, ask: Ask) -> Result<()> {
        let session = &self.session;
        let own = session.device_id();
        let answer = match ask {
            Ask::Transfer(device) => session.spclient().transfer(own, &device, None).await,
            Ask::Volume(device, volume) => {
                let volume = (volume.clamp(0.0, 1.0) * FULL as f32).round() as u32;
                let body = json!({ "volume": volume }).to_string();
                let path = format!("/connect-state/v1/connect/volume/from/{own}/to/{device}");
                let put = http::Method::PUT;
                session
                    .spclient()
                    .request_as_json(&put, &path, None, Some(&body))
                    .await
            }
            Ask::Order(device, order) => {
                let body = command(&order).to_string();
                let path = format!("/connect-state/v1/player/command/from/{own}/to/{device}");
                let post = http::Method::POST;
                session
                    .spclient()
                    .request_as_json(&post, &path, None, Some(&body))
                    .await
            }
        };
        answer.map(drop).map_err(failed)
    }
}

fn failed(error: librespot_core::Error) -> Error {
    Error::Other(error.to_string())
}

/// Milliseconds since 1970 by Spotify's clock.
fn server_time(session: &Session) -> i64 {
    local_time() + session.time_delta() * 1000
}

fn local_time() -> i64 {
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    time.map_or(0, |time| time.as_millis() as i64)
}

/// What the others know about this device.
struct This {
    request: PutStateRequest,
    /// Since when it is the active one.
    since: Option<Instant>,
    /// Spotify has agreed.
    confirmed: bool,
}

impl This {
    fn new(session: &Session, name: &str) -> Self {
        let info = DeviceInfo {
            can_play: true,
            // Phones have their own.
            volume: u16::MAX.into(),
            name: name.to_string(),
            device_id: session.device_id().to_string(),
            device_type: EnumOrUnknown::new(if cfg!(target_os = "android") {
                DeviceType::SMARTPHONE
            } else {
                DeviceType::COMPUTER
            }),
            device_software_version: env!("CARGO_PKG_VERSION").to_string(),
            spirc_version: "3.2.6".to_string(),
            client_id: session.client_id(),
            capabilities: MessageField::some(Capabilities {
                can_be_player: true,
                gaia_eq_connect_id: true,
                is_observable: true,
                is_controllable: true,
                needs_full_player_state: true,
                disable_volume: true,
                command_acks: true,
                supports_playlist_v2: true,
                supports_transfer_command: true,
                supports_command_request: true,
                supports_gzip_pushes: true,
                supports_set_options_command: true,
                supported_types: vec!["audio/track".into(), "audio/episode".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        let player = PlayerState {
            session_id: session.session_id(),
            is_system_initiated: true,
            playback_speed: 1.0,
            play_origin: MessageField::some(PlayOrigin::new()),
            options: MessageField::some(ContextPlayerOptions::new()),
            suppressions: MessageField::some(Suppressions::new()),
            ..Default::default()
        };
        Self {
            request: PutStateRequest {
                member_type: EnumOrUnknown::new(MemberType::CONNECT_STATE),
                device: MessageField::some(ProtoDevice {
                    device_info: MessageField::some(info),
                    player_state: MessageField::some(player),
                    ..Default::default()
                }),
                ..Default::default()
            },
            since: None,
            confirmed: false,
        }
    }

    /// What the host of a Jam plays carries the id of the Jam.
    fn join(&mut self, session: &Session, jam: Option<&Jam>) {
        let id = match jam.filter(|jam| jam.device == session.device_id()) {
            Some(jam) => jam.id.clone(),
            None => session.session_id(),
        };
        let device = self.request.device.mut_or_insert_default();
        device.player_state.mut_or_insert_default().session_id = id;
    }

    fn hear(
        &mut self,
        session: &Session,
        update: std::result::Result<Message, librespot_core::Error>,
        report: &impl Fn(Report),
    ) {
        let payload = match update.map(|message| message.payload) {
            Ok(PayloadValue::Json(text)) => text,
            Ok(PayloadValue::Raw(bytes)) => String::from_utf8(bytes).unwrap_or_default(),
            Ok(PayloadValue::Empty) => return,
            Err(e) => return log::warn!("unreadable news about a Jam: {e}"),
        };
        let Some(news) = News::read(&payload, &session.username()) else {
            return;
        };
        match &news {
            News::Update { jam, .. } => self.join(session, Some(jam)),
            News::Over { .. } | News::Now(_) => self.join(session, None),
        }
        report(Report::Jam(news));
    }

    fn activate(&mut self) {
        if !self.request.is_active {
            self.request.is_active = true;
            self.request.started_playing_at = local_time() as u64;
            self.confirmed = false;
            self.since = Some(Instant::now());
        }
    }

    /// Whether another device has taken over from this one.
    fn lost(&mut self, active: &str) -> bool {
        if !self.request.is_active {
            return false;
        }
        if active == self.request.device.device_info.device_id {
            self.confirmed = true;
            return false;
        }
        let settling = self.since.is_some_and(|since| since.elapsed() < SETTLE);
        if active.is_empty() || active.starts_with(JAM_DEVICE) || (settling && !self.confirmed) {
            return false;
        }
        self.request.is_active = false;
        self.since = None;
        true
    }

    fn show(&mut self, now: &Now, time: i64) {
        let device = self.request.device.mut_or_insert_default();
        device
            .device_info
            .mut_or_insert_default()
            .is_private_session = now.private;
        fill(device.player_state.mut_or_insert_default(), now, time);
    }

    async fn send(&mut self, session: &Session, reason: PutStateReason) -> Result<Option<Cluster>> {
        self.request.put_state_reason = EnumOrUnknown::new(reason);
        self.request.client_side_timestamp = local_time() as u64;
        let answer = session
            .spclient()
            .put_connect_state_request(&self.request)
            .await
            .map_err(failed)?;
        Ok(Cluster::parse_from_bytes(&answer).ok())
    }
}

fn fill(player: &mut PlayerState, now: &Now, time: i64) {
    // Whoever changes the queue tells the entries apart by these.
    let uid = |uri: &str, nth: usize| {
        let mut hash = DefaultHasher::new();
        (uri, nth).hash(&mut hash);
        format!("{:016x}", hash.finish())
    };
    let track = |uri: &str, nth: usize, queued: bool| ProvidedTrack {
        uri: uri.to_string(),
        uid: uid(uri, nth),
        provider: if queued { "queue" } else { "context" }.to_string(),
        ..Default::default()
    };
    player.context_uri.clone_from(&now.context);
    player.context_url = format!("context://{}", now.context);
    player.index = MessageField::some(ContextIndex::new());
    player.track = MessageField::some(track(&now.uri, 0, false));
    let next = &now.next[..now.next.len().min(MAX_NEXT)];
    let before = |index: usize| next[..index].iter().filter(move |uri| **uri == next[index]);
    player.next_tracks = (0..next.len())
        .map(|index| track(&next[index], before(index).count() + 1, index < now.queued))
        .collect();
    let mut revision = DefaultHasher::new();
    next.hash(&mut revision);
    player.queue_revision = revision.finish().to_string();
    // During a pause, the apps want all three to be set.
    player.is_playing = true;
    player.is_paused = !now.playing;
    player.is_buffering = !now.playing;
    player.playback_speed = if now.playing { 1.0 } else { 0.0 };
    player.position_as_of_timestamp = now.position_ms.into();
    player.timestamp = time;
    player.duration = now.duration_ms.into();
    player.restrictions = MessageField::some(Restrictions::new());
    player.options = MessageField::some(ContextPlayerOptions {
        shuffling_context: now.shuffle,
        repeating_context: now.repeat_all,
        repeating_track: now.repeat_one,
        ..Default::default()
    });
}

fn view(cluster: &Cluster, own: &str, time: i64) -> (Vec<Device>, Option<Elsewhere>) {
    let mut devices: Vec<Device> = cluster
        .device
        .iter()
        .filter(|(id, info)| {
            !info.capabilities.hidden && info.can_play && !id.starts_with(JAM_DEVICE)
        })
        .map(|(id, info)| Device {
            id: id.clone(),
            name: info.name.clone(),
            kind: match info.device_type.enum_value_or_default() {
                DeviceType::COMPUTER | DeviceType::CHROMEBOOK => Kind::Computer,
                DeviceType::SMARTPHONE | DeviceType::TABLET | DeviceType::SMARTWATCH => Kind::Phone,
                DeviceType::TV
                | DeviceType::STB
                | DeviceType::CAST_VIDEO
                | DeviceType::GAME_CONSOLE => Kind::Tv,
                _ => Kind::Speaker,
            },
            active: *id == cluster.active_device_id,
            this: id == own,
            volume: (id != own && !info.capabilities.disable_volume)
                .then(|| info.volume.min(FULL) as f32 / FULL as f32),
        })
        .collect();
    devices.sort_by_cached_key(|device| (!device.this, device.name.to_lowercase()));

    let active = devices.iter().find(|device| device.active && !device.this);
    let elsewhere = active.and_then(|device| {
        let player = cluster.player_state.as_ref()?;
        let track = player
            .track
            .as_ref()
            .filter(|track| !track.uri.is_empty())?;
        let text = |key: &str| track.metadata.get(key).cloned().unwrap_or_default();
        let playing = player.is_playing && !player.is_paused;
        let passed = if playing { time - player.timestamp } else { 0 };
        let position = player.position_as_of_timestamp + passed.max(0);
        let cover = ["image_large_url", "image_url"].map(text);
        let (next, queued) = coming(&player.next_tracks);
        Some(Elsewhere {
            device: device.id.clone(),
            context: player.context_uri.clone(),
            uri: track.uri.clone(),
            title: text("title"),
            artist: text("artist_name"),
            cover_url: cover.iter().find_map(|cover| image_address(cover)),
            playing,
            position_ms: position.clamp(0, player.duration.max(0)) as u32,
            duration_ms: player.duration.max(0) as u32,
            shuffle: player.options.shuffling_context,
            repeat_all: player.options.repeating_context,
            repeat_one: player.options.repeating_track,
            next,
            queued,
        })
    });
    (devices, elsewhere)
}

/// What comes next, and how much of it was queued by a user.
fn coming(tracks: &[ProvidedTrack]) -> (Vec<String>, usize) {
    // Between two rounds of a list there is something that is not a track.
    let real = |track: &&ProvidedTrack| {
        let kinds = ["spotify:track:", "spotify:episode:"];
        kinds.iter().any(|kind| track.uri.starts_with(kind))
    };
    let tracks: Vec<_> = tracks.iter().filter(real).take(MAX_NEXT).collect();
    let queued = tracks.iter().take_while(|track| track.provider == "queue");
    let queued = queued.count();
    (
        tracks.iter().map(|track| track.uri.clone()).collect(),
        queued,
    )
}

fn image_address(cover: &str) -> Option<String> {
    let id = cover.strip_prefix("spotify:image:");
    match id {
        Some(id) => Some(format!("https://i.scdn.co/image/{id}")),
        None => cover.starts_with("https://").then(|| cover.to_string()),
    }
}

fn track_uri(track: &ContextTrack) -> Option<String> {
    if let Some(uri) = track.uri.as_ref().filter(|uri| !uri.is_empty()) {
        return Some(uri.clone());
    }
    let id = SpotifyId::from_raw(track.gid.as_deref()?).ok()?;
    Some(SpotifyUri::Track { id }.to_uri())
}

/// The address and the tracks that were sent along.
fn context_of(context: &ProtoContext) -> (Option<String>, Vec<String>) {
    let uri = context.uri.clone().filter(|uri| uri.len() > 1);
    let tracks = context.pages.iter().flat_map(|page| &page.tracks);
    (uri, tracks.filter_map(track_uri).collect())
}

fn orders(command: Command, delta_s: i64) -> Vec<Order> {
    let order = match command {
        Command::Transfer(transfer) => match transfer.data {
            Some(state) => Order::Load(transferred(&state, local_time() + delta_s * 1000)),
            None => return Vec::new(),
        },
        Command::Play(play) => {
            let (context, tracks) = context_of(&play.context);
            let skip = play.options.skip_to.unwrap_or_default();
            let options = play.options.player_options_override.unwrap_or_default();
            Order::Load(Load {
                context,
                tracks,
                track: skip.track_uri.filter(|uri| !uri.is_empty()),
                index: skip.track_index.map(|index| index as usize),
                position_ms: play.options.seek_to.unwrap_or(0),
                paused: play.options.initially_paused.unwrap_or(false),
                shuffle: options.shuffling_context,
                repeat_all: options.repeating_context,
                repeat_one: options.repeating_track,
                queue: Vec::new(),
            })
        }
        Command::Pause(_) => Order::Pause,
        Command::Resume(_) => Order::Resume,
        // The place is in `value`, not in `position`.
        Command::SeekTo(seek) => Order::Seek(seek.value),
        Command::SkipNext(skip) => match skip.track.filter(|track| !track.uri.is_empty()) {
            // A track further down the list.
            Some(track) => Order::Load(Load {
                track: Some(track.uri),
                ..Default::default()
            }),
            None => Order::Next,
        },
        Command::SkipPrev(_) => Order::Previous,
        Command::SetShufflingContext(set) => Order::Shuffle(set.value),
        Command::SetRepeatingContext(set) => Order::RepeatAll(set.value),
        Command::SetRepeatingTrack(set) => Order::RepeatOne(set.value),
        Command::AddToQueue(add) => Order::Enqueue(add.track.uri),
        Command::SetOptions(set) => {
            let all = [
                set.shuffling_context.map(Order::Shuffle),
                set.repeating_context.map(Order::RepeatAll),
                set.repeating_track.map(Order::RepeatOne),
            ];
            return all.into_iter().flatten().collect();
        }
        Command::SetQueue(set) => {
            let (next, queued) = coming(&set.next_tracks);
            Order::Queue(next, queued)
        }
        Command::UpdateContext(_) | Command::Unknown(_) => return Vec::new(),
    };
    vec![order]
}

fn transferred(state: &TransferState, time: i64) -> Load {
    let (context, tracks) = context_of(&state.current_session.context);
    let playback = &state.playback;
    let paused = playback.is_paused.unwrap_or(false);
    let passed = match playback.timestamp {
        Some(then) if !paused => (time - then).max(0),
        _ => 0,
    };
    let position = i64::from(playback.position_as_of_timestamp.unwrap_or(0)) + passed;
    Load {
        context,
        tracks,
        track: track_uri(&playback.current_track),
        index: None,
        position_ms: position.clamp(0, u32::MAX.into()) as u32,
        paused,
        shuffle: state.options.shuffling_context,
        repeat_all: state.options.repeating_context,
        repeat_one: state.options.repeating_track,
        queue: state.queue.tracks.iter().filter_map(track_uri).collect(),
    }
}

/// An order in the words of Spotify's own apps.
pub(crate) fn command(order: &Order) -> Value {
    let command = match order {
        // Further down in what plays already.
        Order::Load(Load {
            context: None,
            tracks,
            track: Some(track),
            ..
        }) if tracks.is_empty() => {
            json!({ "endpoint": "skip_next", "track": { "uri": track } })
        }
        Order::Load(load) => {
            let mut context = json!({});
            match &load.context {
                Some(uri) => {
                    context["uri"] = json!(uri);
                    context["url"] = json!(format!("context://{uri}"));
                }
                None => {
                    let tracks = load.tracks.iter().map(|uri| json!({ "uri": uri }));
                    context["pages"] = json!([{ "tracks": tracks.collect::<Vec<_>>() }]);
                }
            }
            let mut options = json!({
                "license": "on-demand",
                "seek_to": load.position_ms,
                "initially_paused": load.paused,
                "player_options_override": {},
            });
            if let Some(track) = &load.track {
                options["skip_to"] = json!({ "track_uri": track });
            }
            if let Some(shuffle) = load.shuffle {
                options["player_options_override"]["shuffling_context"] = json!(shuffle);
            }
            json!({
                "endpoint": "play",
                "context": context,
                "play_origin": {},
                "options": options,
            })
        }
        Order::Resume => json!({ "endpoint": "resume" }),
        Order::Pause => json!({ "endpoint": "pause" }),
        Order::Next => json!({ "endpoint": "skip_next" }),
        Order::Previous => json!({ "endpoint": "skip_prev" }),
        Order::Seek(to) => json!({ "endpoint": "seek_to", "value": to, "position": to }),
        Order::Shuffle(on) => json!({ "endpoint": "set_shuffling_context", "value": on }),
        Order::RepeatAll(on) => json!({ "endpoint": "set_repeating_context", "value": on }),
        Order::RepeatOne(on) => json!({ "endpoint": "set_repeating_track", "value": on }),
        Order::Enqueue(uri) => json!({
            "endpoint": "add_to_queue",
            "track": { "uri": uri, "provider": "queue" },
        }),
        Order::Queue(next, queued) => {
            let track = |(index, uri): (usize, &String)| {
                let provider = if index < *queued { "queue" } else { "context" };
                json!({ "uri": uri, "provider": provider })
            };
            json!({
                "endpoint": "set_queue",
                "next_tracks": next.iter().enumerate().map(track).collect::<Vec<_>>(),
                "prev_tracks": [],
                "queue_revision": "",
            })
        }
    };
    let mut command = command;
    command["logging_params"] = json!({});
    json!({ "command": command })
}

#[cfg(test)]
mod tests {
    use super::*;
    use librespot_core::dealer::protocol::Request;

    fn load() -> Load {
        Load {
            context: Some("spotify:album:a".into()),
            track: Some("spotify:track:t".into()),
            position_ms: 5000,
            shuffle: Some(true),
            ..Default::default()
        }
    }

    /// What we send to others must be what we understand ourselves.
    #[test]
    fn understands_its_own_orders() {
        for order in [
            Order::Load(load()),
            Order::Load(Load {
                tracks: vec!["spotify:track:x".into(), "spotify:track:y".into()],
                ..Default::default()
            }),
            Order::Resume,
            Order::Pause,
            Order::Next,
            Order::Previous,
            Order::Seek(1234),
            Order::Shuffle(true),
            Order::RepeatAll(false),
            Order::RepeatOne(true),
            Order::Enqueue("spotify:track:q".into()),
            Order::Load(Load {
                track: Some("spotify:track:x".into()),
                ..Default::default()
            }),
            Order::Queue(vec!["spotify:track:q".into(), "spotify:track:x".into()], 1),
        ] {
            let mut body = command(&order);
            body["message_id"] = json!(1);
            body["sent_by_device_id"] = json!("other");
            let request: Request = serde_json::from_value(body).unwrap();
            let understood = orders(request.command, 0);
            let expected = match order {
                // These are always sent.
                Order::Load(load) => Order::Load(Load {
                    index: None,
                    ..load
                }),
                order => order,
            };
            assert_eq!(understood, [expected]);
        }
    }

    #[test]
    fn unknown_orders_are_refused() {
        let request: Request = serde_json::from_value(json!({
            "message_id": 1,
            "sent_by_device_id": "other",
            "command": { "endpoint": "dance" },
        }))
        .unwrap();
        assert!(orders(request.command, 0).is_empty());
    }

    #[test]
    fn goes_on_where_the_other_device_was() {
        let mut state = TransferState::new();
        let playback = state.playback.mut_or_insert_default();
        playback.timestamp = Some(10_000);
        playback.position_as_of_timestamp = Some(3000);
        playback.current_track.mut_or_insert_default().gid = Some(vec![1; 16]);
        let session = state.current_session.mut_or_insert_default();
        session.context.mut_or_insert_default().uri = Some("spotify:album:a".into());
        let load = transferred(&state, 12_000);
        assert_eq!(load.position_ms, 5000);
        assert_eq!(load.context.as_deref(), Some("spotify:album:a"));
        assert!(load.track.unwrap().starts_with("spotify:track:"));
        state.playback.mut_or_insert_default().is_paused = Some(true);
        assert_eq!(transferred(&state, 12_000).position_ms, 3000);
    }

    fn cluster(active: &str) -> Cluster {
        let device = |name: &str, kind| DeviceInfo {
            can_play: true,
            name: name.into(),
            device_type: EnumOrUnknown::new(kind),
            ..Default::default()
        };
        let mut player = PlayerState::new();
        let now = Now {
            uri: "spotify:track:t".into(),
            playing: true,
            position_ms: 1000,
            duration_ms: 60_000,
            repeat_all: true,
            next: vec!["spotify:track:n".into(), "spotify:track:m".into()],
            queued: 1,
            ..Default::default()
        };
        fill(&mut player, &now, 50_000);
        let track = player.track.mut_or_insert_default();
        track.metadata.insert("title".into(), "Song".into());
        let cover = ("image_url".into(), "spotify:image:ab12".into());
        track.metadata.extend([cover]);
        let mut cluster = Cluster {
            active_device_id: active.into(),
            player_state: MessageField::some(player),
            ..Default::default()
        };
        let speaker = device("Kitchen", DeviceType::SPEAKER);
        cluster
            .device
            .insert("own".into(), device("Phone", DeviceType::SMARTPHONE));
        cluster.device.insert("k".into(), speaker);
        cluster
    }

    #[test]
    fn shows_devices_and_what_they_play() {
        let (devices, elsewhere) = view(&cluster("k"), "own", 52_000);
        let names: Vec<_> = devices
            .iter()
            .map(|d| (d.name.as_str(), d.this, d.active))
            .collect();
        assert_eq!(names, [("Phone", true, false), ("Kitchen", false, true)]);
        let elsewhere = elsewhere.unwrap();
        assert_eq!(elsewhere.title, "Song");
        assert_eq!(elsewhere.position_ms, 3000);
        assert!(elsewhere.playing && elsewhere.repeat_all && !elsewhere.shuffle);
        let cover = elsewhere.cover_url.unwrap();
        assert_eq!(cover, "https://i.scdn.co/image/ab12");
        // What plays here is nothing new, and without a device nothing plays.
        assert!(view(&cluster("own"), "own", 0).1.is_none());
        assert!(view(&cluster(""), "own", 0).1.is_none());
        let next = &cluster("k").player_state.next_tracks;
        let providers: Vec<_> = next.iter().map(|t| t.provider.as_str()).collect();
        assert_eq!(providers, ["queue", "context"]);
        assert_eq!((elsewhere.next.len(), elsewhere.queued), (2, 1));
    }

    #[test]
    fn tells_the_same_track_twice_apart() {
        let mut now = Now {
            next: vec!["spotify:track:n".into(); 2],
            ..Default::default()
        };
        let mut player = PlayerState::new();
        fill(&mut player, &now, 0);
        assert_ne!(player.next_tracks[0].uid, player.next_tracks[1].uid);
        let revision = player.queue_revision.clone();
        now.next.pop();
        fill(&mut player, &now, 0);
        assert_ne!(player.queue_revision, revision);
    }

    /// Songs that guests of a Jam add come as a whole new queue.
    #[test]
    fn takes_a_queue_that_was_changed() {
        let track = |uri: &str, provider: &str| json!({ "uri": uri, "provider": provider });
        let request: Request = serde_json::from_value(json!({
            "message_id": 1,
            "sent_by_device_id": "social-connect-ab1",
            "command": {
                "endpoint": "set_queue",
                "next_tracks": [
                    track("spotify:track:q", "queue"),
                    track("spotify:track:a", "context"),
                    track("spotify:delimiter", "context"),
                ],
                "prev_tracks": [],
                "queue_revision": "1",
                "logging_params": {},
            },
        }))
        .unwrap();
        let next = vec!["spotify:track:q".into(), "spotify:track:a".into()];
        assert_eq!(orders(request.command, 0), [Order::Queue(next, 1)]);
    }

    #[test]
    fn notices_when_another_device_takes_over() {
        let mut this = This {
            request: PutStateRequest::new(),
            since: None,
            confirmed: false,
        };
        let device = this.request.device.mut_or_insert_default();
        device.device_info.mut_or_insert_default().device_id = "own".into();
        assert!(!this.lost("other"), "was not active");
        this.activate();
        assert!(!this.lost("other"), "old news");
        assert!(!this.lost("own"));
        assert!(!this.lost(""), "a pause");
        assert!(!this.lost("social-connect-ab1"), "a Jam");
        assert!(this.lost("other"));
        assert!(!this.lost("other"), "only once");
    }
}
