//! Several devices that play the same at the same moment.
//!
//! One of them, the host, plays as always, but half a second later. In that
//! time the finished sound goes to the others over the local network, with
//! the moment at which each part is to be heard. They compare their clocks
//! with that of the host, and stretch or squeeze the sound by so little that
//! nobody hears it, to stay in time.
//!
//! Only the host gets music from Spotify. The others are its speakers.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use serde::{Deserialize, Serialize};

use crate::speaker;

/// For sound and for clocks and questions.
const PORT: u16 = 47_831;
/// So long the sound is on its way.
pub(crate) const DELAY_MS: u32 = 500;
const MOST_DEVICES: usize = 8;
/// Of one message.
const MOST_BYTES: usize = 1024 * 1024;
const MAGIC: &[u8; 4] = b"SDT1";
const PATIENCE: Duration = Duration::from_secs(5);
/// How often threads look whether they are still needed.
const LOOK: Duration = Duration::from_millis(250);
/// Beyond this, the sound jumps to its place at once.
const JUMP_US: f64 = 30_000.0;
/// The most by which the speed changes to stay in time. Not audible.
const MOST_BEND: f64 = 0.003;

// What a message is about.
const SOUND: u8 = 1;
const SILENCE: u8 = 2;
const SHOWN: u8 = 3;
const HELLO: u8 = 4;
const WISH: u8 = 5;
const FIND: u8 = 6;
const HERE: u8 = 7;
const PING: u8 = 8;
const PONG: u8 = 9;

/// Told apart from other copies of the app, so none finds itself.
static OWN: LazyLock<u64> = LazyLock::new(rand::random);

/// What the host plays, for the others to show.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shown {
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub cover_url: Option<String>,
    pub duration_ms: u32,
    pub position_ms: u32,
    pub playing: bool,
}

/// What someone wants from the host.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Wish {
    Play,
    Pause,
    Next,
    Previous,
    Seek(u32),
}

#[derive(Clone, Debug, PartialEq)]
pub enum GroupEvent {
    /// The names of those that play along.
    Devices(Vec<String>),
    Wish(Wish),
    Shown(Shown),
    /// The host is gone.
    Over,
}

pub type OnGroupEvent = Arc<dyn Fn(GroupEvent) + Send + Sync>;

fn now_us() -> f64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64() * 1e6
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// When the next sound is heard. Callbacks come a little early or late, the
/// sound itself does not.
#[derive(Default)]
struct Clock {
    next: Option<f64>,
}

impl Clock {
    fn tick(&mut self, measured: f64, frames: usize, rate: u32) -> f64 {
        let time = match self.next {
            Some(next) if (measured - next).abs() < JUMP_US * 2.0 => {
                next + (measured - next) * 0.05
            }
            _ => measured,
        };
        self.next = Some(time + frames as f64 * 1e6 / f64::from(rate));
        time
    }
}

struct Block {
    /// When its first frame is heard, on the clock of the host.
    time: f64,
    rate: u32,
    samples: Vec<i16>,
}

enum Sent {
    Sound(Block),
    /// What was sent is not to be heard any more.
    Silence,
    Text(Vec<u8>),
}

/// How much later than the system says this device is heard, such as with
/// headphones on Bluetooth. In milliseconds.
#[derive(Clone, Default)]
pub struct Lag(Arc<AtomicI32>);

impl Lag {
    pub fn set(&self, ms: i32) {
        self.0.store(ms, Ordering::Relaxed);
    }

    fn us(&self) -> f64 {
        f64::from(self.0.load(Ordering::Relaxed)) * 1000.0
    }
}

/// Between the player of the host and its speaker.
pub(crate) struct Tap {
    sender: SyncSender<Sent>,
    lag: Lag,
    clock: Clock,
    waiting: VecDeque<(f32, f32)>,
    /// Frames until the last real sound was heard.
    left: usize,
    block: Vec<i16>,
}

impl Tap {
    fn new(sender: SyncSender<Sent>, lag: Lag) -> Self {
        Self {
            sender,
            lag,
            clock: Clock::default(),
            waiting: VecDeque::new(),
            left: 0,
            block: Vec::new(),
        }
    }

    /// The device wants `frames` that are heard after `latency`.
    pub fn run(
        &mut self,
        latency: Duration,
        frames: usize,
        rate: u32,
        mut next: impl FnMut() -> Option<(f32, f32)>,
        mut heard: impl FnMut((f32, f32)),
    ) {
        let delay = rate as usize * DELAY_MS as usize / 1000;
        let measured = now_us() + latency.as_secs_f64() * 1e6;
        let time = self.clock.tick(measured, frames, rate);
        self.waiting
            .resize(self.waiting.len().max(delay), (0.0, 0.0));
        for _ in 0..frames {
            let frame = next();
            self.left = match frame {
                Some(_) => delay,
                None => self.left.saturating_sub(1),
            };
            let frame = frame.unwrap_or_default();
            for side in [frame.0, frame.1] {
                self.block.push((side.clamp(-1.0, 1.0) * 32767.0) as i16);
            }
            self.waiting.push_back(frame);
            heard(self.waiting.pop_front().unwrap_or_default());
        }
        let samples = std::mem::take(&mut self.block);
        if self.left > 0 {
            // Whoever cannot keep up misses something.
            let _ = self.sender.try_send(Sent::Sound(Block {
                time: time + f64::from(DELAY_MS) * 1000.0 + self.lag.us(),
                rate,
                samples,
            }));
        }
    }

    /// Something was not heard yet.
    pub fn rings(&self) -> bool {
        self.left > 0
    }

    /// Forgets what waits.
    pub fn clear(&mut self) {
        self.waiting.clear();
        self.left = 0;
        let _ = self.sender.try_send(Sent::Silence);
    }
}

fn message(kind: u8, parts: &[&[u8]]) -> Vec<u8> {
    let length = parts.iter().map(|part| part.len()).sum::<usize>() as u32;
    let mut bytes = vec![kind];
    bytes.extend(length.to_le_bytes());
    parts.iter().for_each(|part| bytes.extend(*part));
    bytes
}

fn receive(stream: &mut TcpStream) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0; 5];
    stream.read_exact(&mut head)?;
    let length = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if length > MOST_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes)?;
    Ok((head[0], bytes))
}

impl Block {
    fn to_message(&self) -> Vec<u8> {
        let samples: Vec<u8> = self.samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let head = [&self.time.to_le_bytes()[..], &self.rate.to_le_bytes()].concat();
        message(SOUND, &[&head, &samples])
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let (time, rest) = bytes.split_first_chunk()?;
        let (rate, samples) = rest.split_first_chunk()?;
        let block = Self {
            time: f64::from_le_bytes(*time),
            rate: u32::from_le_bytes(*rate),
            samples: samples
                .as_chunks::<2>()
                .0
                .iter()
                .map(|s| i16::from_le_bytes(*s))
                .collect(),
        };
        let sound = (8000..=384_000).contains(&block.rate) && block.samples.len().is_multiple_of(2);
        (sound && block.time.is_finite()).then_some(block)
    }
}

struct Guest {
    id: u64,
    name: String,
    sender: SyncSender<Arc<Vec<u8>>>,
    stream: TcpStream,
}

struct Group {
    over: AtomicBool,
    guests: Mutex<Vec<Guest>>,
    /// For those that come later.
    shown: Mutex<Vec<u8>>,
    event: OnGroupEvent,
}

impl Group {
    fn tell_devices(&self) {
        let names = locked(&self.guests)
            .iter()
            .map(|g| g.name.clone())
            .collect();
        (self.event)(GroupEvent::Devices(names));
    }

    fn leave(&self, id: u64) {
        let before = locked(&self.guests).len();
        locked(&self.guests).retain(|guest| guest.id != id);
        if locked(&self.guests).len() < before {
            self.tell_devices();
        }
    }
}

/// Lets others play along until it is dropped.
pub struct Host {
    group: Arc<Group>,
    sender: SyncSender<Sent>,
}

impl Host {
    pub(crate) fn start(name: &str, lag: Lag, event: OnGroupEvent) -> io::Result<(Self, Tap)> {
        Self::start_at(PORT, name, lag, event)
    }

    fn start_at(port: u16, name: &str, lag: Lag, event: OnGroupEvent) -> io::Result<(Self, Tap)> {
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))?;
        listener.set_nonblocking(true)?;
        let socket = UdpSocket::bind(listener.local_addr()?)?;
        socket.set_read_timeout(Some(LOOK))?;
        let group = Arc::new(Group {
            over: AtomicBool::new(false),
            guests: Mutex::default(),
            shown: Mutex::default(),
            event,
        });
        let (sender, sent) = sync_channel(200);
        let name = name.to_string();
        let shared = group.clone();
        std::thread::spawn(move || answer(&shared, &socket, &name));
        let shared = group.clone();
        std::thread::spawn(move || welcome(&shared, &listener));
        let shared = group.clone();
        std::thread::spawn(move || distribute(&shared, &sent));
        let tap = Tap::new(sender.clone(), lag);
        Ok((Self { group, sender }, tap))
    }

    pub fn show(&self, shown: &Shown) {
        if let Ok(text) = serde_json::to_vec(shown) {
            let _ = self.sender.try_send(Sent::Text(message(SHOWN, &[&text])));
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.group.over.store(true, Ordering::Relaxed);
        for guest in locked(&self.group.guests).drain(..) {
            let _ = guest.stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// Answers questions: who is there, and what time it is.
fn answer(group: &Group, socket: &UdpSocket, name: &str) {
    let mut bytes = [0; 64];
    while !group.over.load(Ordering::Relaxed) {
        let Ok((length, from)) = socket.recv_from(&mut bytes) else {
            continue;
        };
        let Some((&kind, rest)) = bytes[..length]
            .strip_prefix(MAGIC)
            .and_then(<[u8]>::split_first)
        else {
            continue;
        };
        let answer = match kind {
            FIND => [&MAGIC[..], &[HERE], &OWN.to_le_bytes(), name.as_bytes()].concat(),
            PING if rest.len() == 8 => {
                [&MAGIC[..], &[PONG], rest, &now_us().to_le_bytes()].concat()
            }
            _ => continue,
        };
        let _ = socket.send_to(&answer, from);
    }
}

fn welcome(group: &Arc<Group>, listener: &TcpListener) {
    while !group.over.load(Ordering::Relaxed) {
        let Ok((stream, _)) = listener.accept() else {
            std::thread::sleep(LOOK);
            continue;
        };
        let group = group.clone();
        std::thread::spawn(move || {
            if let Err(e) = serve(&group, stream) {
                log::debug!("a device has left: {e}");
            }
        });
    }
}

fn serve(group: &Arc<Group>, mut stream: TcpStream) -> io::Result<()> {
    // Some systems pass this on from the listener.
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    let (HELLO, name) = receive(&mut stream)? else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    stream.set_read_timeout(None)?;
    let name: String = String::from_utf8_lossy(&name).chars().take(60).collect();
    let (sender, messages) = sync_channel::<Arc<Vec<u8>>>(200);
    let id = rand::random();
    {
        let mut guests = locked(&group.guests);
        if guests.len() >= MOST_DEVICES || group.over.load(Ordering::Relaxed) {
            return Ok(());
        }
        let shown = locked(&group.shown).clone();
        if !shown.is_empty() {
            let _ = sender.try_send(Arc::new(shown));
        }
        guests.push(Guest {
            id,
            name,
            sender,
            stream: stream.try_clone()?,
        });
    }
    group.tell_devices();
    let mut writer = stream.try_clone()?;
    std::thread::spawn(move || {
        for message in messages {
            if writer.write_all(&message).is_err() {
                break;
            }
        }
        let _ = writer.shutdown(std::net::Shutdown::Both);
    });
    let ended = loop {
        match receive(&mut stream) {
            Ok((WISH, text)) => {
                if let Ok(wish) = serde_json::from_slice(&text) {
                    (group.event)(GroupEvent::Wish(wish));
                }
            }
            Ok(_) => {}
            Err(e) => break e,
        }
    };
    group.leave(id);
    Err(ended)
}

fn distribute(group: &Group, sent: &Receiver<Sent>) {
    while !group.over.load(Ordering::Relaxed) {
        let bytes = match sent.recv_timeout(LOOK) {
            Ok(Sent::Sound(_)) if locked(&group.guests).is_empty() => continue,
            Ok(Sent::Sound(block)) => block.to_message(),
            Ok(Sent::Silence) => message(SILENCE, &[]),
            Ok(Sent::Text(text)) => {
                locked(&group.shown).clone_from(&text);
                text
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let bytes = Arc::new(bytes);
        for guest in &*locked(&group.guests) {
            if let Err(TrySendError::Full(_)) = guest.sender.try_send(bytes.clone()) {
                log::debug!("{} is too slow", guest.name);
            }
        }
    }
}

/// The sound from the host, and where in it this device is.
#[derive(Default)]
struct Incoming {
    frames: VecDeque<[i16; 2]>,
    rate: u32,
    /// When the first frame is heard, on the clock of the host.
    time: f64,
    /// Between the first frame and the second.
    part: f64,
    playing: bool,
}

impl Incoming {
    fn push(&mut self, block: &Block) {
        let length = self.frames.len() as f64 * 1e6 / f64::from(self.rate.max(1));
        let off = block.time - length - self.time;
        if self.rate != block.rate || self.frames.is_empty() || off.abs() > 20_000.0 {
            self.frames.clear();
            self.part = 0.0;
            self.playing = false;
            self.rate = block.rate;
            self.time = block.time;
        } else {
            // The clocks inside of sound devices are never quite right.
            self.time += off * 0.1;
        }
        self.frames.extend(block.samples.as_chunks::<2>().0);
        // No more than a few seconds, whatever the host does.
        let excess = self.frames.len().saturating_sub(self.rate as usize * 5);
        self.skip(excess);
    }

    fn skip(&mut self, frames: usize) {
        let frames = frames.min(self.frames.len());
        self.frames.drain(..frames);
        self.time += frames as f64 * 1e6 / f64::from(self.rate.max(1));
    }

    /// Fills `out` with what is heard from `heard` on.
    fn render(&mut self, out: &mut [[f32; 2]], heard: f64, out_rate: u32) {
        out.fill([0.0; 2]);
        if self.frames.is_empty() {
            self.playing = false;
            return;
        }
        let per_frame = 1e6 / f64::from(self.rate);
        let late = heard - self.time - self.part * per_frame;
        let mut from = 0;
        let mut bend = 0.0;
        if !self.playing || late.abs() > JUMP_US {
            if late < 0.0 {
                // Its time has not come yet.
                from = (-late / 1e6 * f64::from(out_rate)).round() as usize;
                if from >= out.len() {
                    self.playing = false;
                    return;
                }
            } else {
                let place = self.part + late / per_frame;
                self.skip(place as usize);
                self.part = place.fract();
            }
            self.playing = true;
        } else {
            // Catches up within two seconds.
            bend = (late / 2e6).clamp(-MOST_BEND, MOST_BEND);
        }
        let step = f64::from(self.rate) / f64::from(out_rate) * (1.0 + bend);
        for out in &mut out[from..] {
            let (Some(a), Some(b)) = (self.frames.front(), self.frames.get(1)) else {
                self.playing = false;
                break;
            };
            for side in 0..2 {
                let (a, b) = (f32::from(a[side]), f32::from(b[side]));
                out[side] = (a + (b - a) * self.part as f32) / 32768.0;
            }
            self.part += step;
            let whole = self.part as usize;
            self.skip(whole);
            self.part -= whole as f64;
        }
    }
}

/// How far the clock of the host is ahead.
#[derive(Default)]
struct Offset {
    /// How long the answer took, and what came of it.
    answers: VecDeque<(f64, f64)>,
}

impl Offset {
    fn add(&mut self, asked: f64, host: f64, answered: f64) {
        self.answers
            .push_back((answered - asked, host - (asked + answered) / 2.0));
        if self.answers.len() > 16 {
            self.answers.pop_front();
        }
    }

    /// The fastest answer is the most exact one.
    fn best(&self) -> Option<f64> {
        let fastest = self.answers.iter().min_by(|a, b| a.0.total_cmp(&b.0));
        fastest.map(|(_, offset)| *offset)
    }
}

#[derive(Default)]
struct Along {
    over: AtomicBool,
    incoming: Mutex<Incoming>,
    offset: Mutex<Offset>,
    lost: AtomicBool,
    volume: AtomicI32,
    lag: Lag,
}

/// Plays what a host plays until it is dropped.
pub struct Guesting {
    along: Arc<Along>,
    stream: TcpStream,
    wishes: SyncSender<Wish>,
}

impl Guesting {
    /// Blocking.
    pub fn join(host: SocketAddr, name: &str, lag: Lag, event: OnGroupEvent) -> io::Result<Self> {
        let guesting = Self::connect(host, name, lag, event)?;
        let along = guesting.along.clone();
        // Streams cannot move between threads everywhere.
        std::thread::spawn(move || sound(&along));
        Ok(guesting)
    }

    fn connect(host: SocketAddr, name: &str, lag: Lag, event: OnGroupEvent) -> io::Result<Self> {
        let mut stream = TcpStream::connect_timeout(&host, PATIENCE)?;
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(PATIENCE))?;
        stream.write_all(&message(HELLO, &[name.as_bytes()]))?;
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.connect(host)?;
        let along = Arc::new(Along {
            lag,
            ..Default::default()
        });
        let shared = along.clone();
        std::thread::spawn(move || compare_clocks(&shared, &socket));
        let (shared, mut incoming) = (along.clone(), stream.try_clone()?);
        std::thread::spawn(move || {
            while let Ok((kind, bytes)) = receive(&mut incoming) {
                match kind {
                    SOUND => {
                        if let Some(block) = Block::parse(&bytes) {
                            locked(&shared.incoming).push(&block);
                        }
                    }
                    SILENCE => *locked(&shared.incoming) = Incoming::default(),
                    SHOWN => {
                        if let Ok(shown) = serde_json::from_slice(&bytes) {
                            event(GroupEvent::Shown(shown));
                        }
                    }
                    _ => {}
                }
            }
            if !shared.over.swap(true, Ordering::Relaxed) {
                event(GroupEvent::Over);
            }
        });
        let (wishes, wanted) = sync_channel::<Wish>(20);
        let mut writer = stream.try_clone()?;
        std::thread::spawn(move || {
            for wish in wanted {
                let text = serde_json::to_vec(&wish).unwrap_or_default();
                if writer.write_all(&message(WISH, &[&text])).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            along,
            stream,
            wishes,
        })
    }

    pub fn wish(&self, wish: Wish) {
        let _ = self.wishes.try_send(wish);
    }

    /// While another app talks.
    pub fn duck(&self, on: bool) {
        let down = if on { 80 } else { 0 };
        self.along.volume.store(-down, Ordering::Relaxed);
    }
}

impl Drop for Guesting {
    fn drop(&mut self) {
        self.along.over.store(true, Ordering::Relaxed);
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

fn compare_clocks(along: &Along, socket: &UdpSocket) {
    let _ = socket.set_read_timeout(Some(LOOK));
    let mut asked = 0;
    let mut bytes = [0; 64];
    while !along.over.load(Ordering::Relaxed) {
        let question = [&MAGIC[..], &[PING], &now_us().to_le_bytes()].concat();
        let _ = socket.send(&question);
        while let Ok(length) = socket.recv(&mut bytes) {
            let answered = now_us();
            let times = bytes[..length].strip_prefix(MAGIC);
            let times = times.and_then(|rest| rest.strip_prefix(&[PONG]));
            if let Some((asked, host)) = times.and_then(|t| t.split_first_chunk::<8>()) {
                let Ok(host) = host.try_into() else { continue };
                let (asked, host) = (f64::from_le_bytes(*asked), f64::from_le_bytes(host));
                locked(&along.offset).add(asked, host, answered);
                break;
            }
        }
        asked += 1;
        // Often at first, and then now and then.
        let wait = if asked < 12 { 1 } else { 40 };
        for _ in 0..wait {
            if along.over.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Keeps a sound device open while there is something to hear.
fn sound(along: &Arc<Along>) {
    let mut stream: Option<cpal::Stream> = None;
    let mut quiet = Instant::now();
    while !along.over.load(Ordering::Relaxed) {
        if along.lost.swap(false, Ordering::Relaxed) {
            stream = None;
        }
        if !locked(&along.incoming).frames.is_empty() {
            quiet = Instant::now();
        }
        let wanted = quiet.elapsed() < PATIENCE;
        if !wanted {
            stream = None;
        } else if stream.is_none() {
            match open(along) {
                Ok(opened) => stream = Some(opened),
                Err(e) => {
                    log::warn!("cannot play along: {e}");
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(if wanted { 250 } else { 50 }));
    }
}

fn open(along: &Arc<Along>) -> Result<cpal::Stream, String> {
    let (device, config) = speaker::usual_device()?;
    let stream = match config.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, &config.config(), along.clone()),
        SampleFormat::I16 => build::<i16>(&device, &config.config(), along.clone()),
        SampleFormat::I32 => build::<i32>(&device, &config.config(), along.clone()),
        other => return Err(format!("unknown format {other}")),
    }?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

/// How long it takes until something is heard, as far as the system knows.
pub(crate) fn latency(info: &cpal::OutputCallbackInfo) -> Duration {
    let times = info.timestamp();
    let latency = times.playback.duration_since(&times.callback);
    latency.unwrap_or_default().min(Duration::from_secs(1))
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    along: Arc<Along>,
) -> Result<cpal::Stream, String> {
    let channels = usize::from(config.channels);
    let rate = config.sample_rate.0;
    let mut clock = Clock::default();
    let mut frames = Vec::new();
    let failed = along.clone();
    let play = move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
        frames.resize(out.len() / channels, [0f32; 2]);
        let measured = now_us() + latency(info).as_secs_f64() * 1e6;
        let heard = clock.tick(measured, frames.len(), rate) + along.lag.us();
        match locked(&along.offset).best() {
            Some(offset) => locked(&along.incoming).render(&mut frames, heard + offset, rate),
            None => frames.fill([0.0; 2]),
        }
        let volume = 1.0 + along.volume.load(Ordering::Relaxed) as f32 / 100.0;
        for (out, frame) in out.chunks_mut(channels).zip(&frames) {
            for (channel, sample) in out.iter_mut().enumerate() {
                *sample = T::from_sample(match (channels, channel) {
                    (1, _) => (frame[0] + frame[1]) / 2.0 * volume,
                    (_, 0 | 1) => frame[channel] * volume,
                    _ => 0.0,
                });
            }
        }
    };
    let failed = move |e: cpal::StreamError| {
        log::info!("the sound output changed: {e}");
        failed.lost.store(true, Ordering::Relaxed);
    };
    device
        .build_output_stream(config, play, failed, None)
        .map_err(|e| e.to_string())
}

/// Looks for hosts in the local network for about a second. Blocking.
pub fn find_hosts() -> Vec<(String, SocketAddr)> {
    find_at(SocketAddr::from((Ipv4Addr::BROADCAST, PORT)), Some(*OWN)).unwrap_or_else(|e| {
        log::warn!("cannot look for others: {e}");
        Vec::new()
    })
}

fn find_at(target: SocketAddr, own: Option<u64>) -> io::Result<Vec<(String, SocketAddr)>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_broadcast(true)?;
    socket.set_read_timeout(Some(Duration::from_millis(100)))?;
    let mut found: Vec<(String, SocketAddr)> = Vec::new();
    let begin = Instant::now();
    let mut bytes = [0; 256];
    let mut asked = 0;
    while begin.elapsed() < Duration::from_millis(1200) {
        // Such messages get lost easily.
        if asked < 3 && begin.elapsed() >= Duration::from_millis(asked * 300) {
            socket.send_to(&[&MAGIC[..], &[FIND]].concat(), target)?;
            asked += 1;
        }
        let Ok((length, from)) = socket.recv_from(&mut bytes) else {
            continue;
        };
        let rest = bytes[..length].strip_prefix(MAGIC);
        let rest = rest.and_then(|rest| rest.strip_prefix(&[HERE]));
        let Some((id, name)) = rest.and_then(|rest| rest.split_first_chunk::<8>()) else {
            continue;
        };
        if own != Some(u64::from_le_bytes(*id)) && !found.iter().any(|(_, at)| *at == from) {
            let name = String::from_utf8_lossy(name).into_owned();
            found.push((name, from));
        }
    }
    Ok(found)
}

/// The address of this device in the local network, to type in elsewhere.
pub fn own_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // Sends nothing, but the system chooses a way.
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// The host with this address, as the user typed it.
pub fn host_at(text: &str) -> Option<SocketAddr> {
    let address: IpAddr = text.trim().parse().ok()?;
    Some(SocketAddr::from((address, PORT)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 44_100;

    /// Tells by its height which frame it is.
    fn ramp(from: usize, count: usize) -> Vec<i16> {
        (from..from + count)
            .flat_map(|n| [(n % 20_000) as i16; 2])
            .collect()
    }

    /// Plays along for a while and returns by how many milliseconds the last
    /// frames were off.
    fn off(out_rate: u32, drift: f64, jitter: f64, begin: f64) -> f64 {
        let mut incoming = Incoming::default();
        let mut worst: f64 = 0.0;
        let mut sent = 0;
        let mut time = begin;
        let mut out = vec![[0f32; 2]; 480];
        for round in 0..3000 {
            // Half a second ahead.
            while (sent as f64) / f64::from(RATE) * 1e6 < time + 500_000.0 {
                let block = Block {
                    time: sent as f64 * 1e6 / f64::from(RATE),
                    rate: RATE,
                    samples: ramp(sent, 441),
                };
                incoming.push(&block);
                sent += 441;
            }
            let noise = f64::from(round % 7 - 3) * jitter;
            incoming.render(&mut out, time + noise, out_rate);
            if round > 1500 {
                let frame = f64::from(out[0][0]) * 32768.0;
                let wanted = (time / 1e6 * f64::from(RATE)) % 20_000.0;
                if (100.0..19_000.0).contains(&wanted) {
                    worst = worst.max((frame - wanted).abs() / f64::from(RATE) * 1000.0);
                }
            }
            time += out.len() as f64 / f64::from(out_rate) * 1e6 * (1.0 + drift);
        }
        worst
    }

    #[test]
    fn stays_in_time() {
        assert!(off(44_100, 0.0, 0.0, 0.0) < 0.1);
        // Other rates, crystals that are not exact and callbacks that are
        // late, and someone who comes later.
        assert!(off(48_000, 0.0001, 0.0, 0.0) < 0.5);
        assert!(off(48_000, -0.0001, 300.0, 3_210_000.0) < 1.5);
    }

    #[test]
    fn waits_for_the_moment() {
        let mut incoming = Incoming::default();
        incoming.push(&Block {
            time: 1_000_000.0,
            rate: 1000,
            samples: vec![16_384; 200],
        });
        let mut out = vec![[0f32; 2]; 50];
        incoming.render(&mut out, 900_000.0, 1000);
        assert!(out.iter().all(|frame| frame[0] == 0.0));
        incoming.render(&mut out, 980_000.0, 1000);
        assert_eq!(out[19][0], 0.0);
        assert_eq!(out[20][0], 0.5);
    }

    #[test]
    fn trusts_the_fastest_answer() {
        let mut offset = Offset::default();
        assert_eq!(offset.best(), None);
        offset.add(0.0, 5000.0, 9000.0);
        offset.add(10_000.0, 15_500.0, 11_000.0);
        assert_eq!(offset.best(), Some(5000.0));
    }

    #[test]
    fn the_host_is_as_late_as_it_says() {
        let (sender, sent) = sync_channel(1000);
        let mut tap = Tap::new(sender, Lag::default());
        let (mut count, mut heard) = (0, Vec::new());
        for _ in 0..100 {
            let next = || {
                count += 1;
                Some((count as f32 / 100_000.0, 0.0))
            };
            tap.run(Duration::ZERO, 441, RATE, next, |frame| heard.push(frame.0));
        }
        let delay = (RATE * DELAY_MS / 1000) as usize;
        assert_eq!(heard[delay - 1], 0.0);
        assert_eq!(heard[delay], 1.0 / 100_000.0);
        assert!(tap.rings());
        let first = sent.try_recv();
        assert!(matches!(first, Ok(Sent::Sound(block)) if block.samples.len() == 882));
        tap.clear();
        assert!(!tap.rings());
        assert!(matches!(sent.try_iter().last(), Some(Sent::Silence)));
    }

    #[test]
    fn bad_messages_do_no_harm() {
        assert!(Block::parse(b"").is_none());
        assert!(Block::parse(&[0; 12]).is_none());
        assert!(Block::parse(&[255; 40]).is_none());
        let block = Block {
            time: 7.0,
            rate: RATE,
            samples: vec![1, -2],
        };
        let again = Block::parse(&block.to_message()[5..]).unwrap();
        assert_eq!(
            (again.time, again.rate, again.samples),
            (7.0, RATE, vec![1, -2])
        );
    }

    #[test]
    fn plays_over_the_network() {
        let (events, received) = std::sync::mpsc::channel();
        let from_host: OnGroupEvent = {
            let events = events.clone();
            Arc::new(move |event| drop(events.send(("host", event))))
        };
        let from_guest: OnGroupEvent = Arc::new(move |event| drop(events.send(("guest", event))));
        let port = 47_832;
        let (host, mut tap) = Host::start_at(port, "Kitchen", Lag::default(), from_host).unwrap();
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let found = find_at(address, None).unwrap();
        assert_eq!(found, [("Kitchen".to_string(), address)]);
        assert_eq!(find_at(address, Some(*OWN)).unwrap(), []);

        let shown = Shown {
            title: "Song".into(),
            ..Default::default()
        };
        host.show(&shown);
        std::thread::sleep(Duration::from_millis(400));
        let guest = Guesting::connect(address, "Bath", Lag::default(), from_guest).unwrap();
        let wait = |what: &str| loop {
            let (who, event) = received.recv_timeout(PATIENCE).expect(what);
            if who == what {
                return event;
            }
        };
        assert_eq!(wait("host"), GroupEvent::Devices(vec!["Bath".into()]));
        assert_eq!(wait("guest"), GroupEvent::Shown(shown));
        guest.wish(Wish::Seek(5));
        assert_eq!(wait("host"), GroupEvent::Wish(Wish::Seek(5)));

        // As a sound device does it, in real time.
        let mut count = 0usize;
        for _ in 0..60 {
            let next = || {
                count += 1;
                Some((((count - 1) % 20_000) as f32 / 32767.0, 0.0))
            };
            tap.run(Duration::ZERO, 441, RATE, next, |_| {});
            std::thread::sleep(Duration::from_millis(10));
        }
        // Both clocks are the same here, so the guest must find that, too.
        let offset = locked(&guest.along.offset).best().unwrap();
        assert!(offset.abs() < 2000.0, "{offset} µs");
        let incoming = locked(&guest.along.incoming);
        assert!(incoming.frames.len() > 441 * 50);
        let early = incoming.time - now_us();
        assert!((-700_000.0..500_000.0).contains(&early), "{early} µs");
        drop(incoming);
        drop(host);
        assert_eq!(wait("guest"), GroupEvent::Over);
    }
}
