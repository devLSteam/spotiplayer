//! Connects the [`Machine`] with Spotify, the files and the front end.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use librespot_core::SpotifyUri;
use librespot_playback::audio_backend::{Sink, SinkResult};
use librespot_playback::config::{Bitrate, PlayerConfig};
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;
use librespot_playback::mixer::NoOpVolume;
use librespot_playback::player::{Player, PlayerEvent};
use librespot_playback::SAMPLE_RATE;
use spotiplayer_core::desk::Desk;
use spotiplayer_core::studio::Studio;
use spotiplayer_core::{Client, KeyClaim};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;

use crate::equalizer::Gains;
use crate::files::{Files, Open, Report};
use crate::machine::{Action, Command, Context, Item, Machine, News, Status};
use crate::mix::{Entry, Mix, Plan};
use crate::queue::Repeat;
use crate::speaker::{Begins, Speaker};
use crate::together::{Host, Lag, OnGroupEvent, Tap};
use crate::watch::Watch;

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
}

type Connecting = Pin<Box<dyn Future<Output = Result<Client, String>> + Send>>;

/// How the engine reaches the rest of the app.
pub struct Hooks {
    /// Gives a connected client, signing in if needed.
    pub connect: Box<dyn Fn() -> Connecting + Send + Sync>,
    /// Opens the `file` of an [`Item`].
    pub open: Open,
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

    pub fn set_equalizer(&self, gains: Gains) {
        let _ = self.0.send(Input::Equalizer(gains));
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    None,
    Files,
    Spotify,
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
    inputs: tokio::sync::mpsc::WeakUnboundedSender<Input>,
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
            Input::Broken(reason) => {
                if let Some(uri) = self.machine.item().map(|item| item.uri.clone()) {
                    self.news(&uri, News::Broken(reason));
                }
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
        let mix = self.mix.as_ref()?;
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
            News::Unavailable
                if self.source == Source::Files
                    && SpotifyUri::from_uri(&mixing.item.uri).is_ok() =>
            {
                let item = mixing.item.clone();
                self.load_from_spotify(&item, 0);
            }
            // The machine finds out when it gets there.
            News::Unavailable | News::Refused | News::Broken(_) => {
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
        match self.machine.item().is_some_and(fades) {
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
                if SpotifyUri::from_uri(&item.uri).is_ok() {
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
                Action::Preload(item) => {
                    if item.file.is_some() || self.source != Source::Spotify {
                        continue;
                    }
                    if let (Some((player, _)), Ok(uri)) =
                        (&self.player, SpotifyUri::from_uri(&item.uri))
                    {
                        self.claim = self.claim_keys();
                        player.preload(uri);
                    }
                }
                Action::Play => {
                    self.since = Instant::now();
                    if self.tapped && self.ending.is_none() {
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
            (Source::Spotify, Some((player, _))) => player.pause(),
            _ => {}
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
        self.source = except;
    }

    fn reload(&mut self, position_ms: u32) {
        let actions = self.machine.reload(position_ms);
        self.act(actions, true);
    }

    fn load(&mut self, item: Item, position_ms: u32) {
        match &item.file {
            Some(file) => {
                self.stop(Source::Files);
                self.files.load(
                    item.uri.clone(),
                    file.clone(),
                    item.duration_ms,
                    position_ms,
                );
            }
            None => self.load_from_spotify(&item, position_ms),
        }
    }

    fn load_from_spotify(&mut self, item: &Item, position_ms: u32) {
        self.stop(Source::Spotify);
        let Ok(uri) = SpotifyUri::from_uri(&item.uri) else {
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
            player.load(uri, true, position_ms);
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

fn is_song(item: &Item) -> bool {
    !item.spoken && !item.uri.starts_with("spotify:episode:")
}

fn translate(event: PlayerEvent) -> Option<(String, News)> {
    use PlayerEvent as E;
    let (uri, news) = match event {
        E::Playing {
            track_id,
            position_ms,
            ..
        }
        | E::PositionCorrection {
            track_id,
            position_ms,
            ..
        } => (track_id, News::Playing(position_ms)),
        E::Paused {
            track_id,
            position_ms,
            ..
        } => (track_id, News::Paused(position_ms)),
        E::Seeked {
            track_id,
            position_ms,
            ..
        } => (track_id, News::Seeked(position_ms)),
        E::TimeToPreloadNextTrack { track_id, .. } => (track_id, News::NearEnd),
        E::EndOfTrack { track_id, .. } => (track_id, News::Ended),
        E::Unavailable { track_id, .. } => (track_id, News::Unavailable),
        E::AudioKeyUnavailable { track_id, .. } => (track_id, News::Refused),
        _ => return None,
    };
    Some((uri.to_uri(), news))
}

/// librespot's way to the speaker.
struct Output(Arc<Speaker>);

impl Sink for Output {
    fn start(&mut self) -> SinkResult<()> {
        self.0.open();
        Ok(())
    }

    // Must not fail, as librespot ends the process then.
    fn stop(&mut self) -> SinkResult<()> {
        self.0.close();
        Ok(())
    }

    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        use librespot_playback::audio_backend::SinkError;
        let samples = packet
            .samples()
            .map_err(|e| SinkError::OnWrite(e.to_string()))?;
        if self.0.write(&converter.f64_to_f32(samples), SAMPLE_RATE) {
            Ok(())
        } else {
            Err(SinkError::NotConnected("no sound output".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::files::Media;

    fn item(n: u32, seconds: u32) -> Item {
        Item {
            uri: format!("tone:{n}"),
            title: n.to_string(),
            duration_ms: seconds * 1000,
            file: Some(format!("{n}:{seconds}")),
            ..Default::default()
        }
    }

    type Shown = Arc<Mutex<Vec<(Instant, Snapshot)>>>;

    /// Plays made-up songs of some seconds in a list that is mixed.
    fn play(seconds: &[u32]) -> (Engine, Shown) {
        let shown = Shown::default();
        let hooks = Hooks {
            connect: Box::new(|| Box::pin(async { Err("offline".into()) })),
            open: Arc::new(|file| {
                let (seed, seconds) = file.split_once(':').unwrap();
                Ok(Media::Tone {
                    seed: seed.parse().unwrap(),
                    duration_ms: seconds.parse::<u32>().unwrap() * 1000,
                })
            }),
            streaming: Box::new(|| Streaming {
                kbps: 320,
                normalise: false,
            }),
            event: Box::new({
                let shown = shown.clone();
                move |event| {
                    if let Event::Changed(snapshot) = event {
                        shown.lock().unwrap().push((Instant::now(), *snapshot));
                    }
                }
            }),
        };
        let engine = Engine::start(&tokio::runtime::Handle::current(), hooks);
        let context = Context {
            uri: "list".into(),
            ..Default::default()
        };
        engine.set_mix(Some(Mix {
            context: context.uri.clone(),
            ..Default::default()
        }));
        engine.send(Command::Open {
            context,
            items: (0..).zip(seconds).map(|(n, s)| item(n, *s)).collect(),
            start: Some(0),
            position_ms: 0,
        });
        (engine, shown)
    }

    fn last(shown: &Shown) -> Snapshot {
        shown.lock().unwrap().last().unwrap().1.clone()
    }

    /// When this one began to be heard, after the first of all.
    fn began(shown: &Shown, title: &str) -> Option<f32> {
        let shown = shown.lock().unwrap();
        let at = |title: &str| {
            let is = |s: &Snapshot| {
                s.status == Status::Playing && s.item.as_ref().is_some_and(|i| i.title == title)
            };
            shown.iter().find(|(_, s)| is(s)).map(|(at, _)| *at)
        };
        Some((at(title)? - at("0")?).as_secs_f32())
    }

    async fn wait(seconds: f32) {
        tokio::time::sleep(Duration::from_secs_f32(seconds)).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shows_the_next_song_when_it_is_heard() {
        let (engine, shown) = play(&[18, 20, 20]);
        wait(4.0).await;
        // The next one is loaded long since.
        assert_eq!(last(&shown).item.unwrap().title, "0");
        engine.send(Command::Pause);
        wait(1.0).await;
        assert_eq!(last(&shown).status, Status::Paused);
        engine.send(Command::Play);
        wait(12.0).await;
        // 18 seconds, of which up to 5 are mixed, and the pause.
        let at = began(&shown, "1").unwrap();
        assert!((10.0..15.5).contains(&at), "{at}");
        let now = last(&shown);
        assert_eq!(
            (now.item.unwrap().title.as_str(), now.status),
            ("1", Status::Playing)
        );
        assert!(now.position_ms < 4000, "{}", now.position_ms);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn another_song_may_follow_after_all() {
        let (engine, shown) = play(&[18, 20, 20]);
        wait(3.0).await;
        engine.send(Command::Enqueue(vec![item(7, 20)]));
        wait(1.0).await;
        let now = last(&shown);
        assert_eq!(
            (now.item.unwrap().title.as_str(), now.status),
            ("0", Status::Playing)
        );
        wait(14.5).await;
        let at = began(&shown, "7").unwrap();
        assert!((9.0..18.5).contains(&at), "{at}");
        assert_eq!(began(&shown, "1"), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn seeks_and_skips_while_the_next_song_waits() {
        let (engine, shown) = play(&[18, 20, 20]);
        wait(3.0).await;
        let before = shown.lock().unwrap().len();
        engine.send(Command::Seek(1000));
        // Slow while all tests run.
        while shown.lock().unwrap().len() < before + 3 {
            wait(0.05).await;
        }
        let now = last(&shown);
        assert_eq!(
            (now.item.unwrap().title.as_str(), now.status),
            ("0", Status::Playing)
        );
        assert!(
            (900..1600).contains(&now.position_ms),
            "{}",
            now.position_ms
        );
        wait(1.0).await;
        engine.send(Command::Next);
        wait(1.0).await;
        assert_eq!(last(&shown).item.unwrap().title, "1");
        // The last one has nothing to be mixed with.
        engine.send(Command::JumpTo(0));
        engine.send(Command::Seek(17_000));
        wait(4.5).await;
        let now = last(&shown);
        assert_eq!(
            (now.item.unwrap().title.as_str(), now.status),
            ("2", Status::Paused)
        );
    }
}
