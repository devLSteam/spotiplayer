//! Connects the [`Machine`] with Spotify, the files and the front end.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use librespot_core::SpotifyUri;
use librespot_playback::config::{Bitrate, PlayerConfig};
use librespot_playback::mixer::NoOpVolume;
use librespot_playback::player::{Player, PlayerEvent};
use spotiplayer_core::desk::Desk;
use spotiplayer_core::local::is_local;
use spotiplayer_core::studio::Studio;
use spotiplayer_core::{Client, KeyClaim};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;

use crate::cast::{self, Caster, Lend, Report as FromCast, Target};
use crate::equalizer::Gains;
use crate::files::{Files, Open, Report};
use crate::machine::{Action, Command, Context, Item, Machine, News, Status};
use crate::mix::{Entry, Mix, Plan};
use crate::queue::Repeat;
use crate::speaker::{Begins, Speaker};
use crate::together::{Host, Lag, OnGroupEvent, Tap};
use crate::watch::Watch;

mod librespot;

use self::librespot::{is_song, translate, Output};

/// Downloads wait no longer than this for the player to get its key.
const KEY_TIME: Duration = Duration::from_secs(20);
/// How often to look whether enough was heard for the tempo.
const TEMPO_TIME: Duration = Duration::from_secs(5);
/// What is buffered without fading counts as heard.
const USUAL_MS: u32 = 250;

/// What to ask Spotify for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Streaming {
    /// 96, 160 or 320 kbit/s.
    pub kbps: u32,
    /// All tracks equally loud.
    pub normalise: bool,
}

/// What is playing, to show it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub item: Option<Item>,
    pub context: Context,
    pub status: Status,
    pub position_ms: u32,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub stops_after_track: bool,
    pub speed: f32,
}

#[derive(Clone, Debug)]
pub enum Event {
    Changed(Box<Snapshot>),
    /// What comes next, and how many of these the user queued.
    Queue(Vec<Item>, usize),
    Error(String),
    /// How fast the track with this address is, as far as one can hear it.
    Tempo(String, f32),
    /// This device plays the queue now, or `None` if it plays here again.
    Cast(Option<Target>),
    /// How loud that device is.
    CastVolume(f32),
}

type Connecting = Pin<Box<dyn Future<Output = Result<Client, String>> + Send>>;

/// How the engine reaches the rest of the app.
pub struct Hooks {
    /// Gives a connected client, signing in if needed.
    pub connect: Box<dyn Fn() -> Connecting + Send + Sync>,
    /// Opens the `file` of an [`Item`].
    pub open: Open,
    /// Opens a song for a device in the network.
    pub lend: Lend,
    pub streaming: Box<dyn Fn() -> Streaming + Send + Sync>,
    pub event: Box<dyn Fn(Event) + Send + Sync>,
}

enum Input {
    Command(Command),
    Volume(f32),
    Speed(f32),
    Studio(Box<Studio>),
    Desk(Desk),
    Crossfade(u32),
    Mix(Option<Box<Mix>>),
    Equalizer(Gains),
    FindTempo(String),
    Tap(Option<Tap>),
    Cast(Option<Target>),
    CastVolume(f32),
    /// From the cast with this number.
    FromCast(u64, FromCast),
    News(String, News),
    Connected(Result<Client, String>),
    /// The sound output failed.
    Broken(String),
}

#[derive(Clone)]
pub struct Engine(UnboundedSender<Input>, Arc<Watch>);

impl Engine {
    /// Runs on the current runtime until all copies are dropped.
    pub fn start(runtime: &tokio::runtime::Handle, hooks: Hooks) -> Self {
        let (sender, inputs) = unbounded_channel();
        let watch = Arc::new(Watch::default());
        runtime.spawn(Running::new(hooks, &sender, watch.clone()).run(inputs));
        Self(sender, watch)
    }

    /// What the sound does right now.
    pub fn watch(&self) -> &Watch {
        &self.1
    }

    pub fn send(&self, command: Command) {
        let _ = self.0.send(Input::Command(command));
    }

    /// From 0 to 1, on top of what the user set.
    pub fn set_volume(&self, volume: f32) {
        let _ = self.0.send(Input::Volume(volume));
    }

    /// Of episodes; songs have their own with [`Self::set_studio`].
    pub fn set_speed(&self, speed: f32) {
        let _ = self.0.send(Input::Speed(speed));
    }

    /// What to do to the sound of songs.
    pub fn set_studio(&self, studio: Studio) {
        let _ = self.0.send(Input::Studio(Box::new(studio)));
    }

    /// What a DJ does by hand, heard at once.
    pub fn set_desk(&self, desk: Desk) {
        let _ = self.0.send(Input::Desk(desk));
    }

    /// How long one song goes over into the next, in milliseconds.
    pub fn set_crossfade(&self, ms: u32) {
        let _ = self.0.send(Input::Crossfade(ms));
    }

    /// Mixes the songs while this list plays, instead of the crossfade.
    pub fn set_mix(&self, mix: Option<Mix>) {
        let _ = self.0.send(Input::Mix(mix.map(Box::new)));
    }

    /// Listens to the current track, if it is this one, and reports
    /// [`Event::Tempo`] after a while.
    pub fn find_tempo(&self, uri: String) {
        let _ = self.0.send(Input::FindTempo(uri));
    }

    /// Lets other devices play along. Ends with [`Self::play_alone`].
    pub fn host(&self, name: &str, lag: Lag, event: OnGroupEvent) -> std::io::Result<Host> {
        let (host, tap) = Host::start(name, lag, event)?;
        let _ = self.0.send(Input::Tap(Some(tap)));
        Ok(host)
    }

    pub fn play_alone(&self) {
        let _ = self.0.send(Input::Tap(None));
    }

    /// Plays there instead of here, or here again and paused.
    pub fn cast(&self, target: Option<Target>) {
        let _ = self.0.send(Input::Cast(target));
    }

    /// From 0 to 1, of the device that plays.
    pub fn set_cast_volume(&self, volume: f32) {
        let _ = self.0.send(Input::CastVolume(volume));
    }

    pub fn set_equalizer(&self, gains: Gains) {
        let _ = self.0.send(Input::Equalizer(gains));
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    None,
    Files,
    Spotify,
    Cast,
}

/// The address, if Spotify can play it.
fn on_spotify(uri: &str) -> Option<SpotifyUri> {
    SpotifyUri::from_uri(uri)
        .ok()
        .filter(SpotifyUri::is_playable)
}

struct Ending {
    uri: String,
    /// `None` during a pause.
    at: Option<Instant>,
}

struct Seeking {
    to: u32,
    /// How many answers are still to come, as the user may be quicker.
    waits: u32,
}

/// The next song is loaded already, to be mixed into the end of the current one.
struct Mixing {
    from: String,
    item: Item,
    /// When to look whether it begins. `None` during a pause.
    at: Option<Instant>,
    /// What its source said so far, for when it is the current one.
    news: Vec<News>,
}

/// How often to look while it is not clear yet where the mix begins.
const MIX_TIME: Duration = Duration::from_millis(100);

/// The tempo of a mix is over then, and the place in the song further on by
/// so much.
struct Settling {
    left: Duration,
    /// `None` during a pause.
    at: Option<Instant>,
    shift_ms: i32,
}

/// How far from the place that was asked for a source may begin.
const SEEK_ERROR_MS: u32 = 1500;

struct Running {
    machine: Machine,
    hooks: Hooks,
    speaker: Arc<Speaker>,
    files: Files,
    client: Option<Client>,
    player: Option<(Arc<Player>, Streaming)>,
    source: Source,
    /// Waits for the connection.
    waiting: Option<(Item, u32)>,
    connecting: bool,
    /// Keeps downloads from asking for keys.
    claim: Option<(KeyClaim, Instant)>,
    /// When the position of the machine was right.
    since: Instant,
    /// What the user wants for episodes.
    speed: f32,
    studio: Studio,
    crossfade_ms: u32,
    mix: Option<Box<Mix>>,
    mixing: Option<Mixing>,
    settling: Option<Settling>,
    /// The source is through with this track, but its end was not heard yet.
    ending: Option<Ending>,
    /// Whose tempo is wanted, and when to look for it again.
    tempo: Option<(String, Instant)>,
    /// Others play along, so all hear it later.
    tapped: bool,
    /// The source did not say yet that the track began.
    begins: bool,
    /// The source is on its way to another place.
    seeking: Option<Seeking>,
    /// Plays in place of the speaker.
    cast: Option<(Caster, Target)>,
    /// How many there were.
    casts: u64,
    inputs: tokio::sync::mpsc::WeakUnboundedSender<Input>,
}

/// Whether Spotify can help out if a file is gone.
fn at_spotify(uri: &str) -> bool {
    !is_local(uri) && SpotifyUri::from_uri(uri).is_ok()
}

/// What to open for this. Files of the user go by their address, as only the
/// front end knows where they are.
fn file_of(item: &Item) -> Option<String> {
    let local = is_local(&item.uri).then_some(&item.uri);
    item.file.as_ref().or(local).cloned()
}

impl Running {
    fn new(hooks: Hooks, inputs: &UnboundedSender<Input>, watch: Arc<Watch>) -> Self {
        let send = |sender: tokio::sync::mpsc::WeakUnboundedSender<Input>, input| {
            if let Some(sender) = sender.upgrade() {
                let _ = sender.send(input);
            }
        };
        let weak = inputs.downgrade();
        let speaker = Speaker::new(watch, move |e| send(weak.clone(), Input::Broken(e)));
        let speaker = Arc::new(speaker);
        let weak = inputs.downgrade();
        let report: Report =
            Arc::new(move |uri, news| send(weak.clone(), Input::News(uri.to_string(), news)));
        Self {
            machine: Machine::default(),
            files: Files::new(speaker.clone(), hooks.open.clone(), report),
            speaker,
            client: None,
            player: None,
            source: Source::None,
            waiting: None,
            connecting: false,
            hooks,
            claim: None,
            since: Instant::now(),
            speed: 1.0,
            studio: Studio::default(),
            crossfade_ms: 0,
            mix: None,
            mixing: None,
            settling: None,
            ending: None,
            tempo: None,
            tapped: false,
            begins: false,
            seeking: None,
            cast: None,
            casts: 0,
            inputs: inputs.downgrade(),
        }
    }

    async fn run(mut self, mut inputs: UnboundedReceiver<Input>) {
        loop {
            let expires = self.claim.as_ref().map(|(_, until)| *until);
            let ends = self.ending.as_ref().and_then(|ending| ending.at);
            let mixes = self.mixing.as_ref().and_then(|mixing| mixing.at);
            let settles = self.settling.as_ref().and_then(|settling| settling.at);
            let look = self.tempo.as_ref().map(|(_, at)| *at);
            let input = tokio::select! {
                input = inputs.recv() => match input {
                    Some(input) => input,
                    None => return,
                },
                () = async {
                    match expires {
                        Some(until) => tokio::time::sleep_until(until).await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.claim = None;
                    continue;
                }
                () = async {
                    match look {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.look_for_tempo();
                    continue;
                }
                () = async {
                    match mixes {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.look_for_mix();
                    continue;
                }
                () = async {
                    match settles {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.settle();
                    continue;
                }
                () = async {
                    match ends {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(ending) = self.ending.take() {
                        self.deliver(&ending.uri, News::Ended);
                    }
                    continue;
                }
            };
            self.handle(input);
        }
    }

    fn handle(&mut self, input: Input) {
        match input {
            Input::Command(command) => {
                let position = self.position_ms();
                let actions = self.machine.command(command, position);
                self.since = Instant::now();
                self.act(actions, true);
                self.check_mix(position);
            }
            Input::Volume(volume) => self.speaker.set_volume(volume),
            Input::Speed(speed) => self.change_speed(|running| running.speed = speed),
            Input::Studio(studio) => {
                self.change_speed(|running| running.studio = *studio);
                self.tune();
            }
            Input::Desk(desk) => self.speaker.set_desk(desk),
            Input::Crossfade(ms) => {
                self.crossfade_ms = ms;
                self.speaker.set_ahead(self.ahead_ms());
            }
            Input::Mix(mix) => {
                self.mix = mix;
                self.speaker.set_ahead(self.ahead_ms());
            }
            Input::Equalizer(gains) => self.speaker.set_gains(gains),
            Input::FindTempo(uri) => {
                if self.machine.item().is_some_and(|item| item.uri == uri) {
                    self.speaker.listen(true);
                    self.tempo = Some((uri, Instant::now() + TEMPO_TIME));
                }
            }
            Input::Tap(tap) => {
                // The place in the song is another one with it.
                let position = self.position_ms();
                self.tapped = tap.is_some();
                self.speaker.set_tap(tap);
                self.tune();
                if self.machine.status() != Status::Stopped {
                    self.reload(position);
                }
            }
            Input::Cast(target) => self.set_cast(target),
            Input::CastVolume(volume) => {
                if let Some((caster, _)) = &self.cast {
                    caster.set_volume(volume);
                }
            }
            Input::FromCast(number, report) => {
                if number == self.casts && self.cast.is_some() {
                    self.cast_says(report);
                }
            }
            // It may be from before the music moved to another device.
            Input::News(..) if self.cast.is_some() => {}
            Input::News(uri, news) => self.news(&uri, news),
            Input::Connected(result) => {
                self.connecting = false;
                match result {
                    Ok(client) => {
                        self.client = Some(client);
                        if let Some((item, position)) = self.waiting.take() {
                            self.load_from_spotify(&item, position);
                        }
                    }
                    Err(e) => {
                        if let Some((item, _)) = self.waiting.take() {
                            self.news(&item.uri, News::Broken(e));
                        }
                    }
                }
            }
            Input::Broken(_) if self.cast.is_some() => {}
            Input::Broken(reason) => {
                if let Some(uri) = self.machine.item().map(|item| item.uri.clone()) {
                    self.news(&uri, News::Broken(reason));
                }
            }
        }
    }

    fn set_cast(&mut self, target: Option<Target>) {
        let position = self.position_ms();
        let Some(target) = target else {
            return self.leave_cast(position);
        };
        if self.cast.as_ref().is_some_and(|(_, now)| *now == target) {
            return;
        }
        self.casts += 1;
        let (number, inputs) = (self.casts, self.inputs.clone());
        let report = Arc::new(move |report| {
            if let Some(inputs) = inputs.upgrade() {
                let _ = inputs.send(Input::FromCast(number, report));
            }
        });
        match Caster::start(target.clone(), self.hooks.lend.clone(), report) {
            Ok(caster) => {
                if self.tempo.take().is_some() {
                    self.speaker.listen(false);
                }
                // Ends the source here.
                self.speaker.clear();
                self.stop(Source::None);
                self.cast = Some((caster, target));
                self.reload(position);
                self.speaker.close();
            }
            Err(e) => (self.hooks.event)(Event::Error(e.to_string())),
        }
    }

    fn leave_cast(&mut self, position: u32) {
        if self.cast.take().is_none() {
            return;
        }
        let actions = self.machine.left(position);
        self.since = Instant::now();
        self.act(actions, true);
        (self.hooks.event)(Event::Cast(None));
    }

    fn cast_says(&mut self, report: FromCast) {
        match report {
            FromCast::Connected => {
                let target = self.cast.as_ref().map(|(_, target)| target.clone());
                (self.hooks.event)(Event::Cast(target));
            }
            FromCast::News(uri, news) => self.news(&uri, news),
            FromCast::Turned(uri, playing, position) => {
                if self.machine.item().is_some_and(|item| item.uri == uri) {
                    let command = match playing {
                        true => Command::Play,
                        false => Command::Pause,
                    };
                    self.handle(Input::Command(command));
                    self.news(
                        &uri,
                        match playing {
                            true => News::Playing(position),
                            false => News::Paused(position),
                        },
                    );
                }
            }
            FromCast::Volume(volume) => (self.hooks.event)(Event::CastVolume(volume)),
            FromCast::Lost(reason) => {
                self.leave_cast(self.position_ms());
                (self.hooks.event)(Event::Error(reason));
            }
        }
    }

    fn look_for_tempo(&mut self) {
        let Some((uri, at)) = &mut self.tempo else {
            return;
        };
        let Some(tempo) = self.speaker.tempo() else {
            // Not while it is paused: then there is nothing new to hear.
            *at = Instant::now() + TEMPO_TIME;
            if self.machine.status() == Status::Paused {
                self.tempo = None;
                self.speaker.listen(false);
            }
            return;
        };
        if let Some(bpm) = tempo {
            (self.hooks.event)(Event::Tempo(uri.clone(), bpm));
        }
        self.tempo = None;
    }

    fn news(&mut self, uri: &str, news: News) {
        if self.mixing.as_ref().is_some_and(|m| m.item.uri == uri) {
            return self.news_of_next(news);
        }
        let current = self.machine.item().is_some_and(|item| item.uri == uri);
        if news == News::Ended && current {
            if let Some(plan) = self.plan() {
                return self.start_mix(plan);
            }
        }
        // With so much in the buffer, the end is far from being heard.
        let buffered = self.speaker.buffered_ms();
        let much = self.ahead_ms() > 0 || !self.tapped && buffered > 3 * USUAL_MS;
        if news == News::Ended && much && !self.fades() {
            let left = buffered.saturating_sub(USUAL_MS);
            if current && left > 0 {
                self.ending = Some(Ending {
                    uri: uri.to_string(),
                    at: Some(self.after(left)),
                });
                return;
            }
        }
        self.deliver(uri, news);
    }

    /// How the current song goes over into the next in a list that is mixed.
    fn plan(&self) -> Option<Plan> {
        let mix = self.mix.as_ref().filter(|_| self.cast.is_none())?;
        let (item, next) = (self.machine.item()?, self.machine.follows()?);
        let here = self.machine.context().uri == mix.context;
        if !here || self.tapped || !is_song(item) || !is_song(next) {
            return None;
        }
        let plan = mix.plan(&item.uri, &next.uri, self.are_joined(item, next));
        Some(plan.within(item.duration_ms.min(next.duration_ms)))
    }

    /// Loads the next song while the rest of this one plays.
    fn start_mix(&mut self, plan: Plan) {
        let (Some(item), Some(next)) = (self.machine.item(), self.machine.follows()) else {
            return;
        };
        let (from, item) = (item.uri.clone(), next.clone());
        if self.tempo.take().is_some() {
            self.speaker.listen(false);
        }
        self.seeking = None;
        self.speaker.mix(plan);
        let paused = self.machine.status() == Status::Paused;
        self.mixing = Some(Mixing {
            from,
            item: item.clone(),
            at: (!paused).then(|| Instant::now() + MIX_TIME),
            news: Vec::new(),
        });
        self.load(item, 0);
        if paused {
            self.pause_source();
        }
    }

    fn news_of_next(&mut self, news: News) {
        let Some(mixing) = &mut self.mixing else {
            return;
        };
        match news {
            News::Playing(_) | News::NearEnd | News::Ended => {
                if !mixing.news.contains(&news) {
                    mixing.news.push(news);
                }
            }
            News::Paused(_) | News::Seeked(_) => {}
            News::Unavailable if self.source == Source::Files && at_spotify(&mixing.item.uri) => {
                let item = mixing.item.clone();
                self.load_from_spotify(&item, 0);
            }
            // The machine finds out when it gets there.
            News::Unavailable | News::Refused | News::Barred | News::Broken(_) => {
                self.leave_mix();
            }
        }
    }

    /// The rest of the current song plays as it is.
    fn leave_mix(&mut self) -> bool {
        let Some(mixing) = self.mixing.take() else {
            return false;
        };
        self.stop(Source::None);
        if !self.speaker.leave_mix() {
            return false;
        }
        let left = self.speaker.buffered_ms().saturating_sub(USUAL_MS);
        self.ending = Some(Ending {
            uri: mixing.from,
            at: mixing.at.map(|_| self.after(left)),
        });
        true
    }

    /// Another song may follow now than the one that is loaded.
    fn check_mix(&mut self, position: u32) {
        let next = self.machine.follows().map(|item| &item.uri);
        if self
            .mixing
            .as_ref()
            .is_none_or(|m| Some(&m.item.uri) == next)
        {
            return;
        }
        if !self.leave_mix() {
            return self.reload(position);
        }
        if let Some(plan) = self.plan() {
            self.ending = None;
            self.start_mix(plan);
        }
    }

    fn look_for_mix(&mut self) {
        let begins = self.speaker.begins();
        let (wait, entry) = match begins {
            Begins::Unknown(0) => (None, Entry::default()),
            Begins::Unknown(_) => (Some(MIX_TIME), Entry::default()),
            Begins::In(ms @ 10.., entry) => (Some(self.after(ms) - Instant::now()), entry),
            Begins::In(_, entry) => (None, entry),
        };
        if let (Some(wait), Some(mixing)) = (wait, &mut self.mixing) {
            mixing.at = Some(Instant::now() + wait.min(Duration::from_secs(1)));
            return;
        }
        if let Some(mixing) = self.mixing.take() {
            self.go_over(mixing, entry);
        }
    }

    /// The next song begins to be heard.
    fn go_over(&mut self, mixing: Mixing, entry: Entry) {
        self.speaker.mix_begins();
        let uri = &mixing.item.uri;
        let mut actions = self.machine.news(&mixing.from, News::Ended);
        let count = actions.len();
        actions.retain(|action| !matches!(action, Action::Load { item, .. } if item.uri == *uri));
        if actions.len() == count {
            return self.act(actions, false);
        }
        self.since = Instant::now();
        let mut news = mixing.news;
        let plays = news.iter().any(|news| matches!(news, News::Playing(_)));
        news.retain(|news| !matches!(news, News::Playing(_)));
        if plays {
            self.claim = None;
            actions.retain(|action| *action != Action::Changed);
            actions.extend(self.machine.news(uri, News::Playing(entry.skip_ms)));
        }
        self.begins = !plays;
        self.tune();
        self.speaker.set_ahead(self.ahead_ms());
        let left = Duration::from_millis(entry.length_ms.into()).div_f32(self.speed());
        self.settling = (entry.shift_ms != 0).then(|| Settling {
            left,
            at: Some(Instant::now() + left),
            shift_ms: entry.shift_ms,
        });
        self.act(actions, false);
        for news in news {
            self.news(uri, news);
        }
    }

    fn settle(&mut self) {
        let Some(settling) = self.settling.take() else {
            return;
        };
        let position = self.position_ms();
        let position = position.saturating_add_signed(settling.shift_ms);
        let actions = self.machine.moved(position);
        self.since = Instant::now();
        self.act(actions, false);
    }

    /// How much more than usual is buffered, for songs to fade.
    fn ahead_ms(&self) -> u32 {
        match self.plan() {
            Some(plan) => plan.ahead_ms(),
            None => self.fade_ms(),
        }
    }

    fn fade_ms(&self) -> u32 {
        let fades = |item: &Item| is_song(item) && item.duration_ms > 3 * self.crossfade_ms;
        match self.cast.is_none() && self.machine.item().is_some_and(fades) {
            true => self.crossfade_ms,
            false => 0,
        }
    }

    /// Whether the current song goes over into the next. Not on an album in
    /// its order, where the songs may belong together.
    fn fades(&self) -> bool {
        let (Some(item), Some(next)) = (self.machine.item(), self.machine.follows()) else {
            return false;
        };
        self.fade_ms() > 0 && is_song(next) && !self.are_joined(item, next)
    }

    fn are_joined(&self, item: &Item, next: &Item) -> bool {
        !item.album.is_empty()
            && (&item.album, &item.artist) == (&next.album, &next.artist)
            && !self.machine.queue().shuffle()
    }

    fn deliver(&mut self, uri: &str, news: News) {
        if matches!(news, News::Playing(_)) {
            self.claim = None;
        }
        // The download is gone, so Spotify has to help out.
        if news == News::Unavailable && self.source == Source::Files {
            if let Some(item) = self.machine.item().filter(|item| item.uri == uri).cloned() {
                if at_spotify(&item.uri) {
                    let position = self.machine.position_ms();
                    self.load_from_spotify(&item, position);
                    return;
                }
            }
        }
        let current = self.machine.item().is_some_and(|item| item.uri == uri);
        let news = match current.then(|| self.arrived(news)).flatten() {
            Some(news) => news,
            None => return,
        };
        // The sources are ahead by what is still in the buffer.
        // Not when they begin, but by now they may have gone on.
        let begins = matches!(news, News::Playing(_)) && std::mem::take(&mut self.begins);
        let begins = begins && !self.tapped;
        let heard = |position: u32| match begins {
            true => position,
            false => position.saturating_sub(self.speaker.buffered_ms()),
        };
        let news = match news {
            News::Playing(position) => News::Playing(heard(position)),
            News::Paused(position) => News::Paused(heard(position)),
            other => other,
        };
        let positioned = matches!(news, News::Playing(_) | News::Paused(_));
        let fades = news == News::Ended && self.fades();
        let actions = self.machine.news(uri, news);
        if fades {
            self.speaker.fade();
        }
        if positioned && !actions.is_empty() {
            self.since = Instant::now();
            // The source knows better.
            self.settling = None;
        }
        self.act(actions, false);
    }

    /// Leaves out what a source said before it got to the place it was sent to.
    fn arrived(&mut self, news: News) -> Option<News> {
        let seeking = self.seeking.as_mut();
        match (&news, seeking) {
            (News::Seeked(position), Some(seeking)) => {
                seeking.waits -= 1;
                if seeking.waits > 0 {
                    return None;
                }
                self.seeking = None;
                self.begins = false;
                // What is buffered by now comes after this place. Others
                // hear everything later.
                let position = match self.tapped {
                    true => *position,
                    false => position.saturating_add(self.speaker.buffered_ms()),
                };
                Some(match self.machine.status() {
                    Status::Paused => News::Paused(position),
                    _ => News::Playing(position),
                })
            }
            (News::Seeked(_), None) => None,
            (News::Playing(at) | News::Paused(at), Some(seeking)) => {
                // Otherwise it only went on before it got the order.
                if !self.begins || at.abs_diff(seeking.to) > SEEK_ERROR_MS {
                    return None;
                }
                // It was still loading and began there right away.
                self.seeking = None;
                Some(news)
            }
            _ => Some(news),
        }
    }

    fn seek(&mut self, position_ms: u32) {
        if let Some((_, position)) = &mut self.waiting {
            *position = position_ms;
            return;
        }
        match (self.source, &self.player) {
            (Source::Files, _) => self.files.seek(position_ms),
            (Source::Cast, _) => self.on_cast(|caster| caster.seek(position_ms)),
            (Source::Spotify, Some((player, _))) => player.seek(position_ms),
            _ => return,
        }
        let waits = self.seeking.take().map_or(0, |seeking| seeking.waits);
        self.seeking = Some(Seeking {
            to: position_ms,
            waits: waits + 1,
        });
    }

    /// Where the sound is now.
    fn position_ms(&self) -> u32 {
        let position = self.machine.position_ms();
        if self.machine.status() == Status::Playing && self.seeking.is_none() {
            let elapsed = self.since.elapsed().as_millis() as f32 * self.speed();
            position.saturating_add(elapsed as u32)
        } else {
            position
        }
    }

    fn speed(&self) -> f32 {
        match self.machine.item() {
            _ if self.cast.is_some() => 1.0,
            Some(item) if !is_song(item) => self.speed,
            // Those who play along keep the time of the song.
            _ if self.tapped => 1.0,
            _ => self.studio.tempo,
        }
    }

    /// When so much of the track will have been heard.
    fn after(&self, ms: u32) -> Instant {
        Instant::now() + Duration::from_millis(ms.into()).div_f32(self.speed())
    }

    fn change_speed(&mut self, change: impl FnOnce(&mut Self)) {
        // What was played so far had the old speed.
        let (position, before) = (self.position_ms(), self.speed());
        change(self);
        if self.speed() == before {
            return;
        }
        self.tune();
        let actions = self.machine.moved(position);
        self.since = Instant::now();
        let left = self.speaker.buffered_ms().saturating_sub(USUAL_MS);
        let ends = self.after(left);
        if let Some(at) = self.ending.as_mut().and_then(|ending| ending.at.as_mut()) {
            *at = ends;
        }
        if let Some(at) = self.mixing.as_mut().and_then(|mixing| mixing.at.as_mut()) {
            *at = Instant::now();
        }
        self.act(actions, false);
    }

    /// Tells the speaker how the current track has to sound.
    fn tune(&self) {
        let speed = self.speed();
        if !self.machine.item().is_none_or(is_song) {
            self.speaker.set_speed(speed, 1.0, false);
            self.speaker.set_room(0.0, Default::default());
            return;
        }
        let pitch = if self.tapped {
            1.0
        } else {
            self.studio.factor()
        };
        self.speaker.set_speed(speed, pitch, true);
        self.speaker
            .set_room(self.studio.reverb, self.studio.space.clone());
    }

    /// `by_user` cuts off what is still buffered.
    fn act(&mut self, actions: Vec<Action>, by_user: bool) {
        for action in actions {
            match action {
                Action::Load {
                    item,
                    position_ms,
                    now,
                    ..
                } => {
                    self.since = Instant::now();
                    self.ending = None;
                    self.seeking = None;
                    (self.mixing, self.settling) = (None, None);
                    self.begins = true;
                    if now {
                        self.speaker.clear();
                    }
                    if self.tempo.take().is_some() {
                        self.speaker.listen(false);
                    }
                    self.tune();
                    self.speaker.set_ahead(self.ahead_ms());
                    self.load(item, position_ms);
                }
                Action::Preload(item) if self.cast.is_some() => {
                    if cast::may(&item) {
                        self.on_cast(|caster| caster.preload(item));
                    }
                }
                Action::Preload(item) => {
                    if let Some(file) = file_of(&item) {
                        // It may have to be loaded from the network first.
                        let open = self.hooks.open.clone();
                        std::thread::spawn(move || drop(open(&file, &|| true)));
                        continue;
                    }
                    if self.source != Source::Spotify {
                        continue;
                    }
                    if let (Some((player, _)), Some(uri)) = (&self.player, on_spotify(&item.uri)) {
                        self.claim = self.claim_keys();
                        player.preload(uri);
                    }
                }
                Action::Play => {
                    self.since = Instant::now();
                    if self.tapped && self.ending.is_none() && self.cast.is_none() {
                        // What was on its way when the pause began was
                        // never heard.
                        let position = self.machine.position_ms();
                        self.speaker.clear();
                        self.seek(position);
                    }
                    let left = self.speaker.buffered_ms().saturating_sub(USUAL_MS);
                    let ends = self.after(left);
                    if let Some(ending) = &mut self.ending {
                        ending.at = Some(ends);
                        self.speaker.open();
                        continue;
                    }
                    if let Some(settling) = &mut self.settling {
                        settling.at = Some(Instant::now() + settling.left);
                    }
                    if let Some(mixing) = &mut self.mixing {
                        // The next song may still be on its way.
                        mixing.at = Some(Instant::now());
                        self.speaker.open();
                    }
                    match (self.source, &self.player) {
                        (Source::Files, _) => self.files.play(),
                        (Source::Cast, _) => self.on_cast(Caster::play),
                        (Source::Spotify, Some((player, _))) => player.play(),
                        _ => {}
                    }
                }
                Action::Pause => {
                    self.speaker.hold();
                    if let Some(ending) = &mut self.ending {
                        ending.at = None;
                        continue;
                    }
                    if let Some(mixing) = &mut self.mixing {
                        mixing.at = None;
                    }
                    if let Some(settling) = &mut self.settling {
                        let at = settling.at.take().unwrap_or_else(Instant::now);
                        settling.left = at.saturating_duration_since(Instant::now());
                    }
                    self.pause_source();
                }
                Action::Stop => {
                    self.ending = None;
                    self.seeking = None;
                    (self.mixing, self.settling) = (None, None);
                    if by_user {
                        self.speaker.clear();
                        self.speaker.hold();
                    }
                    self.stop(Source::None);
                    self.speaker.close();
                }
                Action::Seek(position) => {
                    self.since = Instant::now();
                    self.speaker.clear();
                    if self.tempo.is_some() {
                        self.speaker.listen(true);
                    }
                    self.settling = None;
                    if self.ending.take().is_some() || self.mixing.take().is_some() {
                        // The source has let go of the track.
                        self.reload(position);
                        continue;
                    }
                    self.seek(position);
                }
                Action::Changed => (self.hooks.event)(Event::Changed(Box::new(self.snapshot()))),
                Action::QueueChanged => {
                    self.speaker.set_ahead(self.ahead_ms());
                    let queue = self.machine.queue();
                    let next = queue.upcoming().cloned().collect();
                    (self.hooks.event)(Event::Queue(next, queue.queued_len()));
                }
                Action::Error(e) => (self.hooks.event)(Event::Error(e)),
            }
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            item: self.machine.item().cloned(),
            context: self.machine.context().clone(),
            status: match self.machine.status() {
                Status::Playing if self.seeking.is_some() => Status::Loading,
                status => status,
            },
            position_ms: self.position_ms(),
            shuffle: self.machine.queue().shuffle(),
            repeat: self.machine.queue().repeat(),
            speed: self.speed(),
            stops_after_track: self.machine.stops_after_track(),
        }
    }

    fn pause_source(&self) {
        match (self.source, &self.player) {
            (Source::Files, _) => self.files.pause(),
            (Source::Cast, _) => self.on_cast(Caster::pause),
            (Source::Spotify, Some((player, _))) => player.pause(),
            _ => {}
        }
    }

    fn on_cast(&self, act: impl FnOnce(&Caster)) {
        if let Some((caster, _)) = &self.cast {
            act(caster);
        }
    }

    /// Ends the other sources.
    fn stop(&mut self, except: Source) {
        self.waiting = None;
        if except != Source::Files && self.source == Source::Files {
            self.files.stop();
        }
        if except != Source::Spotify && self.source == Source::Spotify {
            if let Some((player, _)) = &self.player {
                player.stop();
            }
        }
        if except != Source::Cast && self.source == Source::Cast {
            self.on_cast(Caster::stop);
        }
        self.source = except;
    }

    fn reload(&mut self, position_ms: u32) {
        let actions = self.machine.reload(position_ms);
        self.act(actions, true);
    }

    fn load(&mut self, item: Item, position_ms: u32) {
        if self.cast.is_some() {
            if !cast::may(&item) {
                self.stop(Source::None);
                return self.news(&item.uri, News::Barred);
            }
            self.stop(Source::Cast);
            return self.on_cast(|caster| caster.load(item, position_ms));
        }
        match file_of(&item) {
            Some(file) => {
                self.stop(Source::Files);
                self.files
                    .load(item.uri.clone(), file, item.duration_ms, position_ms);
            }
            None => self.load_from_spotify(&item, position_ms),
        }
    }

    fn load_from_spotify(&mut self, item: &Item, position_ms: u32) {
        if self.cast.is_some() {
            return;
        }
        self.stop(Source::Spotify);
        let Some(uri) = on_spotify(&item.uri) else {
            self.news(&item.uri, News::Unavailable);
            return;
        };
        let connected = self.client.as_ref().is_some_and(Client::is_connected);
        if !connected {
            self.client = None;
            self.waiting = Some((item.clone(), position_ms));
            if !self.connecting {
                self.connecting = true;
                let connect = (self.hooks.connect)();
                let inputs = self.inputs.clone();
                tokio::spawn(async move {
                    let result = connect.await;
                    if let Some(inputs) = inputs.upgrade() {
                        let _ = inputs.send(Input::Connected(result));
                    }
                });
            }
            return;
        }
        self.claim = self.claim_keys();
        if let Some(player) = self.player() {
            // The user may have paused while it connected.
            let play = self.machine.status() != Status::Paused;
            player.load(uri, play, position_ms);
        }
    }

    fn claim_keys(&self) -> Option<(KeyClaim, Instant)> {
        let claim = self.client.as_ref()?.claim_keys();
        Some((claim, Instant::now() + KEY_TIME))
    }

    /// The player for the current settings and connection.
    fn player(&mut self) -> Option<Arc<Player>> {
        let session = self.client.as_ref()?.session();
        let wanted = (self.hooks.streaming)();
        if let Some((player, streaming)) = &self.player {
            if *streaming == wanted && !player.is_invalid() {
                player.set_session(session);
                return Some(player.clone());
            }
        }
        let config = PlayerConfig {
            bitrate: match wanted.kbps {
                0..=96 => Bitrate::Bitrate96,
                97..=160 => Bitrate::Bitrate160,
                161..=320 => Bitrate::Bitrate320,
                _ => Bitrate::Lossless,
            },
            normalisation: wanted.normalise,
            ..Default::default()
        };
        let speaker = Output(self.speaker.clone());
        let player = Player::new(config, session, Box::new(NoOpVolume), move || {
            Box::new(speaker)
        });
        let mut events = player.get_player_event_channel();
        let inputs = self.inputs.clone();
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                let Some((uri, news)) = translate(event) else {
                    continue;
                };
                let Some(inputs) = inputs.upgrade() else {
                    return;
                };
                let _ = inputs.send(Input::News(uri, news));
            }
        });
        // The old one ends with its thread, which must not hold this one up.
        if let Some(old) = self.player.replace((player.clone(), wanted)) {
            std::thread::spawn(move || drop(old));
        }
        Some(player)
    }
}

#[cfg(test)]
mod tests;
