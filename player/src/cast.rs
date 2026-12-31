//! Plays on Chromecast devices and network players instead of here. They get
//! an address of a small server in this app and load the song from there.
//!
//! The queue stays with the [`Engine`](crate::Engine); this only stands in for
//! the sound output. What may be cast at all is decided in [`Offer::new`].

use std::fs::File;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use spotiplayer_core::casting;

use crate::files::{Wanted, BLOCKED, NEAR_END_MS};
use crate::machine::{Item, News};

mod chromecast;
mod dlna;
mod find;
mod serve;

pub use dlna::Renderer;
pub use find::find;
use serve::{Offer, Server};

/// Opens a song by its address. Must refuse files that came from Spotify with
/// [`io::ErrorKind::PermissionDenied`]. May block.
pub type Lend = Arc<dyn Fn(&str, Wanted) -> io::Result<File> + Send + Sync>;

/// How a device wants to be talked to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Way {
    Chromecast(SocketAddr),
    Dlna(Renderer),
}

/// A device that can play.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub id: String,
    pub name: String,
    /// It has a screen.
    pub screen: bool,
    pub way: Way,
}

/// What the device gets to know about a song.
struct Media {
    url: String,
    kind: &'static str,
    title: String,
    artist: String,
    cover: Option<String>,
    duration_ms: u32,
}

#[derive(Debug, PartialEq)]
enum Heard {
    State {
        playing: bool,
        position_ms: u32,
    },
    Ended,
    /// It cannot play this song.
    Failed,
    Volume(f32),
    /// Somebody ended it or plays something else there.
    Gone,
}

/// A connection to a device. All of it may block for a moment.
trait Remote {
    /// The address of this device that the other one can reach.
    fn here(&self) -> IpAddr;
    /// It is told again if it does not begin at this place or paused.
    fn load(&mut self, media: &Media, position_ms: u32, play: bool) -> io::Result<()>;
    fn play(&mut self) -> io::Result<()>;
    fn pause(&mut self) -> io::Result<()>;
    fn seek(&mut self, position_ms: u32) -> io::Result<()>;
    /// Only the song. The connection stays.
    fn stop(&mut self) -> io::Result<()>;
    fn set_volume(&mut self, volume: f32) -> io::Result<()>;
    /// Waits a little for news.
    fn listen(&mut self) -> io::Result<Vec<Heard>>;
    fn leave(&mut self);
}

fn connect(way: &Way) -> io::Result<Box<dyn Remote>> {
    Ok(match way {
        Way::Chromecast(address) => Box::new(chromecast::Chromecast::connect(*address)?),
        Way::Dlna(renderer) => Box::new(dlna::Dlna::connect(renderer)?),
    })
}

#[derive(Debug)]
pub(crate) enum Report {
    Connected,
    News(String, News),
    /// Somebody paused it there, or went on.
    Turned(String, bool, u32),
    Volume(f32),
    Lost(String),
}

pub(crate) type OnReport = Arc<dyn Fn(Report) + Send + Sync>;

enum Order {
    Load(Item, u32, u64),
    Next(Item),
    Opened(u64, io::Result<Offer>),
    NextOpened(String, io::Result<Offer>),
    Play,
    Pause,
    Seek(u32),
    Stop,
    Volume(f32),
}

/// Plays on one device until it is dropped.
pub(crate) struct Caster {
    orders: Sender<Order>,
    /// The number of the last load, higher once it is not wanted any more.
    last: Arc<AtomicU64>,
}

impl Drop for Caster {
    fn drop(&mut self) {
        self.last.fetch_add(1, Ordering::Relaxed);
    }
}

impl Caster {
    pub fn start(target: Target, lend: Lend, report: OnReport) -> io::Result<Self> {
        let (orders, waiting) = channel();
        let last = Arc::new(AtomicU64::new(0));
        let caster = Self {
            orders,
            last: last.clone(),
        };
        // Apart from the orders, so that these end with the caster.
        let (opened, results) = channel();
        std::thread::Builder::new()
            .name("cast".into())
            .spawn(move || {
                let lost = match connect(&target.way) {
                    Ok(mut remote) => {
                        let ended = Playing::new(&mut *remote, lend, &report, last, opened)
                            .and_then(|mut playing| playing.run(&waiting, &results));
                        remote.leave();
                        ended
                    }
                    Err(e) => Err(e),
                };
                if let Err(e) = lost {
                    // The rest of the error may have an address.
                    log::warn!("casting ended: {}", e.kind());
                    report(Report::Lost(match e.kind() {
                        GONE => format!("{} stopped playing", target.name),
                        _ => format!("Lost the connection to {}", target.name),
                    }));
                }
            })?;
        Ok(caster)
    }

    fn send(&self, order: Order) {
        let _ = self.orders.send(order);
    }

    pub fn load(&self, item: Item, position_ms: u32) {
        let number = self.last.fetch_add(1, Ordering::Relaxed) + 1;
        self.send(Order::Load(item, position_ms, number));
    }

    /// Prepares what comes next.
    pub fn preload(&self, item: Item) {
        self.send(Order::Next(item));
    }

    pub fn play(&self) {
        self.send(Order::Play);
    }

    pub fn pause(&self) {
        self.send(Order::Pause);
    }

    pub fn seek(&self, position_ms: u32) {
        self.send(Order::Seek(position_ms));
    }

    pub fn stop(&self) {
        self.last.fetch_add(1, Ordering::Relaxed);
        self.send(Order::Stop);
    }

    pub fn set_volume(&self, volume: f32) {
        self.send(Order::Volume(volume.clamp(0.0, 1.0)));
    }
}

/// Somebody ended it at the device.
const GONE: io::ErrorKind = io::ErrorKind::ConnectionAborted;
/// How long a device may take to do what it was told.
const PATIENCE: Duration = Duration::from_secs(4);
/// Smaller differences in the position are not worth telling.
const DRIFT_MS: u32 = 1500;

/// The song at the device.
struct Song {
    item: Item,
    number: u64,
    /// The device was told to load it.
    sent: bool,
    /// It began there.
    begun: bool,
    /// What the user wants.
    playing: bool,
    position_ms: u32,
    /// When the position was right.
    since: Instant,
    /// Until when the device may still tell what was before the last order.
    settles: Option<Instant>,
    /// Something was ordered before it began, which it could not do then.
    late: bool,
    near_end: bool,
    url: String,
}

impl Song {
    fn position_ms(&self) -> u32 {
        match self.playing && self.begun {
            true => self
                .position_ms
                .saturating_add(self.since.elapsed().as_millis() as u32),
            false => self.position_ms,
        }
    }

    fn is_at(&mut self, position_ms: u32) {
        self.position_ms = position_ms;
        self.since = Instant::now();
    }

    fn settle(&mut self) {
        self.settles = Some(Instant::now() + PATIENCE);
    }
}

struct Playing<'a> {
    remote: &'a mut dyn Remote,
    server: Server,
    lend: Lend,
    report: &'a OnReport,
    last: Arc<AtomicU64>,
    opened: Sender<Order>,
    song: Option<Song>,
    /// The address of the next song, and where it is offered.
    next: Option<(String, Option<(String, &'static str)>)>,
}

impl<'a> Playing<'a> {
    fn new(
        remote: &'a mut dyn Remote,
        lend: Lend,
        report: &'a OnReport,
        last: Arc<AtomicU64>,
        opened: Sender<Order>,
    ) -> io::Result<Self> {
        let server = Server::start(remote.here())?;
        report(Report::Connected);
        Ok(Self {
            remote,
            server,
            lend,
            report,
            last,
            opened,
            song: None,
            next: None,
        })
    }

    fn run(&mut self, orders: &Receiver<Order>, results: &Receiver<Order>) -> io::Result<()> {
        loop {
            loop {
                match orders.try_recv() {
                    Ok(order) => self.order(order)?,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }
            while let Ok(order) = results.try_recv() {
                self.order(order)?;
            }
            for heard in self.remote.listen()? {
                self.heard(heard)?;
            }
            self.look_ahead();
        }
    }

    fn news(&self, uri: &str, news: News) {
        (self.report)(Report::News(uri.to_string(), news));
    }

    /// Opens a song in the background, as it may have to be loaded first.
    fn open(&self, item: &Item, number: u64, next: bool) {
        let (lend, last, opened) = (self.lend.clone(), self.last.clone(), self.opened.clone());
        let item = item.clone();
        std::thread::spawn(move || {
            let offer = Offer::new(&item, &lend, &|| last.load(Ordering::Relaxed) == number);
            let _ = opened.send(match next {
                true => Order::NextOpened(item.uri, offer),
                false => Order::Opened(number, offer),
            });
        });
    }

    /// Only these two can be loaded from here.
    fn withdraw_others(&self) {
        let song = self.song.as_ref().map(|song| song.url.as_str());
        let next = self.next.as_ref().and_then(|(_, at)| at.as_ref());
        self.server.only(song, next.map(|(url, _)| url.as_str()));
    }

    fn order(&mut self, order: Order) -> io::Result<()> {
        match order {
            Order::Load(item, position_ms, number) => {
                if self.last.load(Ordering::Relaxed) != number {
                    return Ok(());
                }
                if self.song.take().is_some_and(|song| song.sent) {
                    self.remote.stop()?;
                }
                let uri = item.uri.clone();
                self.song = Some(Song {
                    item,
                    number,
                    sent: false,
                    begun: false,
                    playing: true,
                    position_ms,
                    since: Instant::now(),
                    settles: None,
                    late: false,
                    near_end: false,
                    url: String::new(),
                });
                match self.next.take() {
                    Some((next, Some((url, kind)))) if next == uri => {
                        self.begin(url, kind)?;
                    }
                    _ => {
                        self.withdraw_others();
                        let song = self.song.as_ref().expect("just set");
                        self.open(&song.item, number, false);
                    }
                }
            }
            Order::Opened(number, offer) => {
                let Some(song) = self.song.as_ref().filter(|song| song.number == number) else {
                    return Ok(());
                };
                let uri = song.item.uri.clone();
                match offer {
                    Ok(offer) => {
                        let kind = offer.kind;
                        let url = self.server.offer(offer);
                        self.begin(url, kind)?;
                    }
                    Err(e) => {
                        self.song = None;
                        self.news(
                            &uri,
                            match e.kind() {
                                io::ErrorKind::PermissionDenied => News::Barred,
                                BLOCKED => News::Broken(e.to_string()),
                                _ => News::Unavailable,
                            },
                        );
                    }
                }
            }
            Order::Next(item) => {
                if self.next.as_ref().is_none_or(|(uri, _)| *uri != item.uri) {
                    self.next = Some((item.uri.clone(), None));
                    self.withdraw_others();
                    self.open(&item, self.last.load(Ordering::Relaxed), true);
                }
            }
            Order::NextOpened(uri, offer) => {
                let wanted = self.next.as_ref().is_some_and(|(next, _)| *next == uri);
                match offer {
                    Ok(offer) if wanted => {
                        let kind = offer.kind;
                        self.next = Some((uri, Some((self.server.offer(offer), kind))));
                    }
                    // It is tried again when it is its turn.
                    _ if wanted => self.next = None,
                    _ => {}
                }
            }
            Order::Play | Order::Pause => {
                let play = matches!(order, Order::Play);
                let Some(song) = &mut self.song else {
                    return Ok(());
                };
                song.is_at(song.position_ms());
                let changed = std::mem::replace(&mut song.playing, play) != play;
                if song.sent && !song.begun {
                    song.late = true;
                } else if song.sent && changed {
                    song.settle();
                    match play {
                        true => self.remote.play()?,
                        false => self.remote.pause()?,
                    }
                }
            }
            Order::Seek(position_ms) => {
                let Some(song) = &mut self.song else {
                    return Ok(());
                };
                song.is_at(position_ms);
                song.near_end = false;
                let uri = song.item.uri.clone();
                if song.sent && !song.begun {
                    song.late = true;
                } else if song.sent {
                    song.settle();
                    self.remote.seek(position_ms)?;
                }
                self.news(&uri, News::Seeked(position_ms));
            }
            Order::Stop => {
                if self.song.take().is_some_and(|song| song.sent) {
                    self.remote.stop()?;
                }
                self.next = None;
                self.withdraw_others();
            }
            Order::Volume(volume) => self.remote.set_volume(volume)?,
        }
        Ok(())
    }

    fn begin(&mut self, url: String, kind: &'static str) -> io::Result<()> {
        let Some(song) = &mut self.song else {
            return Ok(());
        };
        song.url = url;
        song.sent = true;
        let item = &song.item;
        let media = Media {
            url: song.url.clone(),
            kind,
            title: item.title.clone(),
            artist: item.artist.clone(),
            // Files on this device are not for others.
            cover: item
                .cover_url
                .clone()
                .filter(|url| url.starts_with("https://")),
            duration_ms: item.duration_ms,
        };
        self.remote.load(&media, song.position_ms, song.playing)?;
        self.withdraw_others();
        Ok(())
    }

    fn heard(&mut self, heard: Heard) -> io::Result<()> {
        match heard {
            Heard::Volume(volume) => (self.report)(Report::Volume(volume)),
            Heard::Gone => return Err(GONE.into()),
            Heard::Ended | Heard::Failed => {
                let Some(song) = self.song.take_if(|song| song.sent) else {
                    return Ok(());
                };
                self.news(
                    &song.item.uri,
                    match heard {
                        Heard::Ended => News::Ended,
                        _ => News::Unavailable,
                    },
                );
            }
            Heard::State {
                playing,
                position_ms,
            } => {
                let Some(song) = self.song.as_mut().filter(|song| song.sent) else {
                    return Ok(());
                };
                // Not all players begin where they should.
                let missed = song.position_ms > position_ms.saturating_add(2 * DRIFT_MS);
                let missed = !song.begun && (missed || playing != song.playing);
                if std::mem::take(&mut song.late) || missed {
                    song.begun = true;
                    song.is_at(song.position_ms);
                    song.settle();
                    self.remote.seek(song.position_ms)?;
                    return match song.playing {
                        true => self.remote.play(),
                        false => self.remote.pause(),
                    };
                }
                let off = song.position_ms().abs_diff(position_ms) > DRIFT_MS;
                let settling = song.settles.is_some_and(|until| Instant::now() < until);
                if settling && (playing != song.playing || off) {
                    return Ok(());
                }
                let first = !std::mem::replace(&mut song.begun, true);
                let turned = playing != song.playing;
                let settled = song.settles.take().is_some();
                song.playing = playing;
                song.is_at(position_ms);
                let uri = song.item.uri.clone();
                if turned {
                    (self.report)(Report::Turned(uri, playing, position_ms));
                } else if first || off || settled {
                    let news = match playing {
                        true => News::Playing(position_ms),
                        false => News::Paused(position_ms),
                    };
                    self.news(&uri, news);
                }
            }
        }
        Ok(())
    }

    fn look_ahead(&mut self) {
        let Some(song) = &mut self.song else { return };
        let end = song.item.duration_ms.saturating_sub(NEAR_END_MS);
        if song.begun && !song.near_end && song.position_ms() >= end {
            song.near_end = true;
            let uri = song.item.uri.clone();
            self.news(&uri, News::NearEnd);
        }
    }
}

/// Whether this may be cast at all.
pub(crate) fn may(item: &Item) -> bool {
    casting::origin(&item.uri).is_some()
}

#[cfg(test)]
mod tests;
