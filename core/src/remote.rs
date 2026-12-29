//! Lets one device of a user work the player of another, wherever it is.
//!
//! All devices of a user meet in a channel that nobody else can join (see
//! [`crate::realtime`]). That alone is not enough: whoever gets into the
//! account must not get to the player. So two devices are paired once. The
//! one that is worked shows a code, and both agree on a key with it (SPAKE2),
//! so that nobody who listens can try codes later. From then on everything
//! between them is encrypted with that key, new for each connection, and
//! counted, so that nothing works twice.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use hmac::{Hmac, Mac};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};

use crate::auth::write_secret;
use crate::desk::Desk;
use crate::realtime::{Channel, Find, Heard};

/// How often a guest shows that it is still there.
const STILL: Duration = Duration::from_secs(5);
const GONE: Duration = Duration::from_secs(16);
/// How long to wait for the other device at first.
const ANSWER: Duration = Duration::from_secs(8);
/// Moves are put together for so long, to spare the server.
const TOGETHER: Duration = Duration::from_millis(45);
/// The same for what the player does.
const SHOW: Duration = Duration::from_millis(350);
const CODE_LASTS: Duration = Duration::from_secs(120);
/// After so many codes that were not used, nobody can pair for a while.
const MOST_CODES: usize = 5;
const REST: Duration = Duration::from_secs(600);
const MOST_GUESTS: usize = 4;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    Desk(Desk),
    Tempo(f32),
    Reverb(f32),
    Toggle,
    Next,
    Previous,
    /// The next song, while this one ends in an echo.
    Out,
    /// Jumps to a mark of the song, or sets it if there is none.
    Cue(u8),
    Forget(u8),
    /// So many beats on, or back.
    Jump(i8),
}

/// What the player does, for the other device.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shown {
    pub title: String,
    pub artist: String,
    /// Its address.
    pub cover: String,
    pub playing: bool,
    pub desk: Desk,
    pub tempo: f32,
    pub reverb: f32,
    /// Which marks are set.
    pub cues: [bool; 4],
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Somebody works this device.
    Came(String),
    Order(Order),
    /// Nobody works this device any more.
    Empty,
    /// Another device wants to pair, and has to know this code.
    Code {
        name: String,
        code: String,
    },
    /// The code is no longer needed.
    CodeOver,
    /// What the device plays that is worked from here.
    Shown(Box<Shown>),
    /// That device shows a code, which has to be entered here.
    NeedsCode,
    /// The code was wrong; it shows a new one.
    WrongCode,
    /// It does not answer, or no longer.
    Left,
}

pub type OnEvent = Arc<dyn Fn(Event) + Send + Sync>;

#[derive(Clone, Serialize, Deserialize)]
struct Partner {
    name: String,
    key: String,
}

/// Those that were paired, by the names of their devices in the account.
type Partners = BTreeMap<String, Partner>;

fn keyed(key: &[u8], parts: &[&str]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("takes keys of any length");
    for part in parts {
        // So that one part cannot reach into the next.
        mac.update(&(part.len() as u64).to_le_bytes());
        mac.update(part.as_bytes());
    }
    mac.finalize().into_bytes().into()
}

fn proves(key: &[u8], parts: &[&str], proof: &str) -> bool {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("takes keys of any length");
    for part in parts {
        mac.update(&(part.len() as u64).to_le_bytes());
        mac.update(part.as_bytes());
    }
    let proof = STANDARD.decode(proof).unwrap_or_default();
    mac.verify_slice(&proof).is_ok()
}

fn random() -> String {
    STANDARD.encode(rand::random::<[u8; 16]>())
}

/// One direction of a connection.
struct Seal {
    cipher: ChaCha20Poly1305,
    count: u64,
    about: String,
}

impl Seal {
    /// `nonces` of the guest and of the host.
    fn new(key: &str, nonces: [&str; 2], way: &str) -> Self {
        let key = keyed(key.as_bytes(), &[nonces[0], nonces[1], way]);
        Self {
            cipher: ChaCha20Poly1305::new(&key.into()),
            count: 0,
            about: nonces.concat(),
        }
    }

    fn nonce(count: u64) -> Nonce {
        let mut nonce = Nonce::default();
        nonce[..8].copy_from_slice(&count.to_le_bytes());
        nonce
    }

    fn close(&mut self, what: &impl Serialize) -> Value {
        self.count += 1;
        let text = serde_json::to_vec(what).unwrap_or_default();
        let closed = self.cipher.encrypt(
            &Self::nonce(self.count),
            Payload {
                msg: &text,
                aad: self.about.as_bytes(),
            },
        );
        json!({"count": self.count, "text": STANDARD.encode(closed.unwrap_or_default())})
    }

    /// Something may get lost on the way, but nothing comes twice or late.
    fn open<T: DeserializeOwned>(&mut self, said: &Value) -> Option<T> {
        let count = said["count"].as_u64().filter(|count| *count > self.count)?;
        let closed = STANDARD.decode(said["text"].as_str()?).ok()?;
        let open = self.cipher.decrypt(
            &Self::nonce(count),
            Payload {
                msg: &closed,
                aad: self.about.as_bytes(),
            },
        );
        let text = open.ok()?;
        self.count = count;
        serde_json::from_slice(&text).ok()
    }
}

/// What a guest says inside.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Inside {
    Hello(String),
    Order(Order),
    Still,
    Bye,
}

struct Guest {
    hears: Seal,
    says: Seal,
    /// It proved that it has the key.
    known: bool,
    last: Instant,
}

struct Invited {
    guest: String,
    name: String,
    code: String,
    until: Instant,
    /// Once somebody tried the code: the key it leads to.
    key: Option<Vec<u8>>,
}

/// The device that is worked from here.
struct Target {
    device: String,
    nonce: String,
    seals: Option<(Seal, Seal)>,
    since: Instant,
    last: Instant,
    said: Instant,
    /// The user has to enter a code first.
    asked: bool,
    pairing: Option<Spake2<Ed25519Group>>,
}

enum Ask {
    Heard(Heard),
    Host(bool),
    Show(Box<Shown>),
    Reach(String),
    Pair(String),
    Order(Order),
    Leave,
    Refuse,
    Forget,
    End,
}

/// Everything that is not the network, so that it can be tried without.
struct Desks {
    device: String,
    name: String,
    path: PathBuf,
    partners: Partners,
    host: bool,
    guests: HashMap<String, Guest>,
    invited: Option<Invited>,
    /// When codes were shown that nobody used.
    codes: Vec<Instant>,
    shown: Shown,
    /// What the guests know, and since when.
    told: Option<(Shown, Instant)>,
    target: Option<Target>,
    orders: Vec<Order>,
    out: Vec<Value>,
    event: OnEvent,
}

fn password(code: &str) -> Password {
    Password::new(code.as_bytes())
}

impl Desks {
    fn tell(&self, event: Event) {
        (self.event)(event);
    }

    fn say(&mut self, to: &str, kind: &str, more: Value) {
        let mut said = json!({"from": self.device, "to": to, "kind": kind});
        if let (Some(said), Value::Object(more)) = (said.as_object_mut(), more) {
            said.extend(more);
        }
        self.out.push(said);
    }

    fn keep(&self) {
        if let Err(e) = write_secret(&self.path, &self.partners) {
            log::warn!("cannot keep the paired devices: {e}");
        }
    }

    fn known_guests(&self) -> usize {
        self.guests.values().filter(|guest| guest.known).count()
    }

    fn remove_guest(&mut self, device: &str) {
        let known = self.guests.remove(device).is_some_and(|guest| guest.known);
        if known && self.known_guests() == 0 {
            self.tell(Event::Empty);
        }
    }

    fn end_code(&mut self) {
        if self.invited.take().is_some() {
            self.tell(Event::CodeOver);
        }
    }

    /// Somebody without a key wants in: the user here sees a code.
    fn invite(&mut self, guest: &str, name: &str, now: Instant) {
        self.codes.retain(|at| now.duration_since(*at) < REST);
        if self.codes.len() >= MOST_CODES {
            return self.say(guest, "busy", json!({}));
        }
        // Another one has to wait until this code is over.
        if let Some(invited) = &self.invited {
            if invited.guest != guest {
                return self.say(guest, "busy", json!({}));
            }
        }
        self.codes.push(now);
        let code = format!("{:06}", rand::random_range(0..1_000_000));
        let name: String = name.chars().filter(|c| !c.is_control()).take(40).collect();
        self.invited = Some(Invited {
            guest: guest.into(),
            name: name.clone(),
            code: code.clone(),
            until: now + CODE_LASTS,
            key: None,
        });
        self.say(guest, "code", json!({}));
        self.tell(Event::Code { name, code });
    }

    /// Said to this device as the one that is worked.
    fn host_heard(&mut self, from: &str, kind: &str, said: &Value, now: Instant) {
        let text = |key: &str| said[key].as_str().unwrap_or_default().to_string();
        match kind {
            "open" => {
                // The other one may have lost its key.
                let partner = self.partners.get(from).filter(|_| said["key"] == true);
                let Some(partner) = partner else {
                    return self.invite(from, &text("name"), now);
                };
                let theirs = text("nonce");
                if theirs.len() < 16
                    || self.guests.len() >= MOST_GUESTS && !self.guests.contains_key(from)
                {
                    return;
                }
                let own = random();
                let nonces = [theirs.as_str(), own.as_str()];
                let hears = Seal::new(&partner.key, nonces, "order");
                let says = Seal::new(&partner.key, nonces, "show");
                let proof = keyed(partner.key.as_bytes(), &[&theirs, &own, "host"]);
                self.remove_guest(from);
                let guest = Guest {
                    hears,
                    says,
                    known: false,
                    last: now,
                };
                self.guests.insert(from.into(), guest);
                let proof = STANDARD.encode(proof);
                self.say(from, "opened", json!({"nonce": own, "proof": proof}));
            }
            "pair" => self.pair_heard(from, &text("text"), now),
            "paired" => {
                let Some(invited) = self.invited.as_ref().filter(|i| i.guest == from) else {
                    return;
                };
                let Some(key) = &invited.key else { return };
                if !proves(key, &["guest", from, &self.device], &text("proof")) {
                    return;
                }
                let partner = Partner {
                    name: invited.name.clone(),
                    key: STANDARD.encode(key),
                };
                self.partners.insert(from.into(), partner);
                self.codes.clear();
                self.keep();
                self.end_code();
                self.say(from, "welcome", json!({}));
            }
            "order" => {
                let Some(guest) = self.guests.get_mut(from) else {
                    // It was forgotten here, or this app was started again.
                    return self.say(from, "gone", json!({}));
                };
                let Some(inside) = guest.hears.open::<Inside>(said) else {
                    return;
                };
                guest.last = now;
                match inside {
                    Inside::Hello(name) if !guest.known => {
                        guest.known = true;
                        self.told = None;
                        self.tell(Event::Came(name.chars().take(60).collect()));
                    }
                    Inside::Order(order) if guest.known => self.tell(Event::Order(order)),
                    Inside::Bye => self.remove_guest(from),
                    // Shows in return that this one is still there, too.
                    Inside::Still if guest.known => self.told = None,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Each code can be tried once.
    fn pair_heard(&mut self, from: &str, text: &str, now: Instant) {
        let own = self.device.clone();
        let Some(invited) = self.invited.as_mut().filter(|i| i.guest == from) else {
            return self.say(from, "code", json!({}));
        };
        if invited.key.is_some() || invited.until < now {
            let name = invited.name.clone();
            self.invite(from, &name, now);
            return;
        }
        let (state, answer) = Spake2::<Ed25519Group>::start_b(
            &password(&invited.code),
            &Identity::new(from.as_bytes()),
            &Identity::new(own.as_bytes()),
        );
        let theirs = STANDARD.decode(text).unwrap_or_default();
        let Ok(key) = state.finish(&theirs) else {
            return;
        };
        let proof = STANDARD.encode(keyed(&key, &["host", from, &own]));
        invited.key = Some(key);
        let answer = json!({"text": STANDARD.encode(answer), "proof": proof});
        self.say(from, "pair_answer", answer);
    }

    fn open(&mut self, device: &str, now: Instant) {
        let nonce = random();
        let key = self.partners.contains_key(device);
        let hello = json!({"nonce": nonce, "name": self.name, "key": key});
        self.say(device, "open", hello);
        self.target = Some(Target {
            device: device.into(),
            nonce,
            seals: None,
            since: now,
            last: now,
            said: now,
            asked: false,
            pairing: None,
        });
        self.orders.clear();
    }

    fn lose(&mut self) {
        if self.target.take().is_some() {
            self.orders.clear();
            self.tell(Event::Left);
        }
    }

    /// Said by the device that is worked from here.
    fn guest_heard(&mut self, kind: &str, said: &Value, now: Instant) {
        let text = |key: &str| said[key].as_str().unwrap_or_default().to_string();
        let Some(target) = &mut self.target else {
            return;
        };
        match kind {
            "code" => {
                let again = std::mem::replace(&mut target.asked, true);
                target.pairing = None;
                target.last = now;
                self.partners
                    .remove(&self.target.as_ref().expect("is there").device);
                self.tell(if again {
                    Event::WrongCode
                } else {
                    Event::NeedsCode
                });
            }
            "busy" => self.lose(),
            "gone" if target.seals.is_some() => {
                let device = target.device.clone();
                self.open(&device, now);
            }
            "opened" if target.seals.is_none() => {
                let Some(partner) = self.partners.get(&target.device) else {
                    return;
                };
                let theirs = text("nonce");
                let parts = [target.nonce.as_str(), theirs.as_str(), "host"];
                if !proves(partner.key.as_bytes(), &parts, &text("proof")) {
                    let device = target.device.clone();
                    self.partners.remove(&device);
                    return self.open(&device, now);
                }
                let nonces = [target.nonce.as_str(), theirs.as_str()];
                let mut says = Seal::new(&partner.key, nonces, "order");
                let hello = says.close(&Inside::Hello(self.name.clone()));
                let hears = Seal::new(&partner.key, nonces, "show");
                target.seals = Some((says, hears));
                (target.last, target.said) = (now, now);
                let device = target.device.clone();
                self.say(&device, "order", hello);
            }
            "pair_answer" => {
                let Some(state) = target.pairing.take() else {
                    return;
                };
                let device = target.device.clone();
                let answer = STANDARD.decode(text("text")).unwrap_or_default();
                let key = state.finish(&answer).ok();
                let parts = ["host", &self.device, &device];
                let Some(key) = key.filter(|key| proves(key, &parts, &text("proof"))) else {
                    // It makes a new code once it hears of this.
                    let hello = json!({"nonce": random(), "name": self.name, "key": false});
                    return self.say(&device, "open", hello);
                };
                let proof = STANDARD.encode(keyed(&key, &["guest", &self.device, &device]));
                let partner = Partner {
                    name: String::new(),
                    key: STANDARD.encode(key),
                };
                self.partners.insert(device.clone(), partner);
                self.keep();
                self.say(&device, "paired", json!({"proof": proof}));
            }
            "welcome" if target.asked => {
                let device = target.device.clone();
                self.open(&device, now);
            }
            "show" => {
                let Some((_, hears)) = &mut target.seals else {
                    return;
                };
                if let Some(shown) = hears.open::<Shown>(said) {
                    target.last = now;
                    self.tell(Event::Shown(Box::new(shown)));
                }
            }
            "bye" => {
                let Some((_, hears)) = &mut target.seals else {
                    return;
                };
                if hears.open::<Inside>(said).is_some() {
                    self.lose();
                }
            }
            _ => {}
        }
    }

    fn heard(&mut self, said: &Value, now: Instant) {
        let part = |key: &str| said[key].as_str().unwrap_or_default().to_string();
        let (from, to, kind) = (part("from"), part("to"), part("kind"));
        if to != self.device || from.is_empty() || from.len() > 64 {
            return;
        }
        if matches!(kind.as_str(), "open" | "pair" | "paired" | "order") {
            if self.host {
                self.host_heard(&from, &kind, said, now);
            }
        } else if self.target.as_ref().is_some_and(|t| t.device == from) {
            self.guest_heard(&kind, said, now);
        }
    }

    fn pair(&mut self, code: &str) {
        let code: String = code.chars().filter(char::is_ascii_digit).collect();
        let own = self.device.clone();
        let Some(target) = self.target.as_mut().filter(|target| target.asked) else {
            return;
        };
        let (state, text) = Spake2::<Ed25519Group>::start_a(
            &password(&code),
            &Identity::new(own.as_bytes()),
            &Identity::new(target.device.as_bytes()),
        );
        let device = target.device.clone();
        target.pairing = Some(state);
        self.say(&device, "pair", json!({"text": STANDARD.encode(text)}));
    }

    fn inside(&mut self, what: &Inside, now: Instant) {
        let Some(target) = &mut self.target else {
            return;
        };
        let Some((says, _)) = &mut target.seals else {
            return;
        };
        let closed = says.close(what);
        target.said = now;
        let device = target.device.clone();
        self.say(&device, "order", closed);
    }

    fn stop_hosting(&mut self) {
        let guests = std::mem::take(&mut self.guests);
        let known = guests.values().any(|guest| guest.known);
        for (device, mut guest) in guests {
            let bye = guest.says.close(&Inside::Bye);
            self.say(&device, "bye", bye);
        }
        self.end_code();
        self.told = None;
        if known {
            self.tell(Event::Empty);
        }
    }

    /// Whatever is due.
    fn tick(&mut self, now: Instant) {
        for order in latest(std::mem::take(&mut self.orders)) {
            self.inside(&Inside::Order(order), now);
        }
        if let Some(target) = &self.target {
            let open = target.seals.is_some();
            let silent = now.duration_since(target.last);
            let lost = match (open, target.asked) {
                (true, _) => silent > GONE,
                (false, true) => silent > CODE_LASTS,
                (false, false) => now.duration_since(target.since) > ANSWER,
            };
            if lost {
                self.lose();
            } else if open && now.duration_since(target.said) > STILL {
                self.inside(&Inside::Still, now);
            }
        }
        if self.invited.as_ref().is_some_and(|i| i.until < now) {
            self.end_code();
        }
        let gone = self
            .guests
            .iter()
            .filter(|(_, guest)| now.duration_since(guest.last) > GONE);
        let gone: Vec<String> = gone.map(|(device, _)| device.clone()).collect();
        gone.iter().for_each(|device| self.remove_guest(device));
        let due = self
            .told
            .as_ref()
            .is_none_or(|(told, at)| *told != self.shown && now.duration_since(*at) > SHOW);
        if due && self.known_guests() > 0 {
            let shown = self.shown.clone();
            let known = self.guests.iter_mut().filter(|(_, guest)| guest.known);
            let said: Vec<_> = known
                .map(|(device, guest)| (device.clone(), guest.says.close(&shown)))
                .collect();
            for (device, closed) in said {
                self.say(&device, "show", closed);
            }
            self.told = Some((shown, now));
        }
    }

    /// Whether it goes on.
    fn ask(&mut self, ask: Ask, now: Instant) -> bool {
        match ask {
            Ask::Heard(Heard::Said(said)) => self.heard(&said, now),
            // Whoever was asked before did not hear it.
            Ask::Heard(Heard::Joined) => {
                if let Some(target) = &self.target {
                    let device = target.device.clone();
                    self.open(&device, now);
                }
            }
            Ask::Heard(Heard::Lost) => {}
            Ask::Host(on) => {
                if self.host && !on {
                    self.stop_hosting();
                }
                self.host = on;
            }
            Ask::Show(shown) => self.shown = *shown,
            Ask::Reach(device) => self.open(&device, now),
            Ask::Pair(code) => self.pair(&code),
            Ask::Order(order) => self.orders.push(order),
            Ask::Leave => {
                self.inside(&Inside::Bye, now);
                self.target = None;
                self.orders.clear();
            }
            Ask::Refuse => self.end_code(),
            Ask::Forget => {
                self.stop_hosting();
                self.partners.clear();
                self.keep();
            }
            Ask::End => {
                self.inside(&Inside::Bye, now);
                self.stop_hosting();
                return false;
            }
        }
        true
    }
}

/// Of several moves of the same knob, only the last counts.
fn latest(orders: Vec<Order>) -> Vec<Order> {
    let mut kept: Vec<Order> = Vec::new();
    for order in orders {
        if let Some(last) = kept.last_mut() {
            let same = match (&*last, &order) {
                // Pads must not get lost between two moves.
                (Order::Desk(a), Order::Desk(b)) => a.touched() == b.touched(),
                (Order::Tempo(_), Order::Tempo(_)) | (Order::Reverb(_), Order::Reverb(_)) => true,
                _ => false,
            };
            if same {
                *last = order;
                continue;
            }
        }
        kept.push(order);
    }
    kept
}

/// The connection to the other devices of the user, until it is dropped.
pub struct Link {
    asks: Sender<Ask>,
}

impl Link {
    /// `device` and `name` are those of this one; `path` is where the keys of
    /// paired devices are kept.
    pub fn new(find: Find, device: &str, name: &str, path: PathBuf, event: OnEvent) -> Self {
        let (asks, wanted) = channel();
        let hears = asks.clone();
        let channel = Channel::join(find, move |heard| drop(hears.send(Ask::Heard(heard))));
        let desks = desks(device, name, path, event);
        std::thread::spawn(move || run(desks, &wanted, |said| channel.say(said)));
        Self { asks }
    }

    /// Only with itself, for trying things out.
    pub fn alone(device: &str, name: &str, path: PathBuf, event: OnEvent) -> Self {
        let (asks, wanted) = channel();
        let hears = asks.clone();
        let mut desks = desks(device, name, path, event);
        desks.partners.insert(
            device.into(),
            Partner {
                name: name.into(),
                key: random(),
            },
        );
        std::thread::spawn(move || {
            run(desks, &wanted, move |said| {
                let _ = hears.send(Ask::Heard(Heard::Said(said)));
            });
        });
        Self { asks }
    }

    fn ask(&self, ask: Ask) {
        let _ = self.asks.send(ask);
    }

    /// Whether others may work this device.
    pub fn host(&self, on: bool) {
        self.ask(Ask::Host(on));
    }

    /// What plays here now.
    pub fn show(&self, shown: Shown) {
        self.ask(Ask::Show(Box::new(shown)));
    }

    /// Works that device from now on.
    pub fn reach(&self, device: &str) {
        self.ask(Ask::Reach(device.into()));
    }

    /// The code that it shows.
    pub fn pair(&self, code: &str) {
        self.ask(Ask::Pair(code.into()));
    }

    pub fn send(&self, order: Order) {
        self.ask(Ask::Order(order));
    }

    pub fn leave(&self) {
        self.ask(Ask::Leave);
    }

    /// Nobody is to pair with the code that is shown.
    pub fn refuse(&self) {
        self.ask(Ask::Refuse);
    }

    /// All devices have to pair again.
    pub fn forget(&self) {
        self.ask(Ask::Forget);
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.ask(Ask::End);
    }
}

fn desks(device: &str, name: &str, path: PathBuf, event: OnEvent) -> Desks {
    let kept = std::fs::read_to_string(&path).ok();
    let partners = kept.and_then(|text| serde_json::from_str(&text).ok());
    Desks {
        device: device.into(),
        name: name.into(),
        path,
        partners: partners.unwrap_or_default(),
        host: false,
        guests: HashMap::new(),
        invited: None,
        codes: Vec::new(),
        shown: Shown::default(),
        told: None,
        target: None,
        orders: Vec::new(),
        out: Vec::new(),
        event,
    }
}

fn run(mut desks: Desks, wanted: &Receiver<Ask>, say: impl Fn(Value)) {
    let mut last = Instant::now();
    loop {
        // Rarely if nobody is there.
        let quiet = desks.target.is_none() && desks.guests.is_empty() && desks.invited.is_none();
        let wait = if quiet {
            GONE
        } else {
            Duration::from_millis(200)
        };
        let mut next = match wanted.recv_timeout(wait) {
            Ok(ask) => Some(ask),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // The first move goes at once, those that follow together.
        let until = last + TOGETHER;
        let mut on = true;
        while let Some(ask) = next.take() {
            on = desks.ask(ask, Instant::now());
            let left = until.saturating_duration_since(Instant::now());
            if on && !left.is_zero() {
                next = wanted.recv_timeout(left).ok();
            }
        }
        last = Instant::now();
        desks.tick(last);
        desks.out.drain(..).for_each(&say);
        if !on {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Side {
        desks: Desks,
        events: Receiver<Event>,
    }

    fn side(device: &str, folder: &std::path::Path) -> Side {
        let (sender, events) = channel();
        let sender = Mutex::new(sender);
        let event = move |event| drop(sender.lock().unwrap().send(event));
        let path = folder.join(device);
        Side {
            desks: desks(device, device, path, Arc::new(event)),
            events,
        }
    }

    impl Side {
        fn events(&self) -> Vec<Event> {
            self.events.try_iter().collect()
        }
    }

    /// Both hear everything until nobody says anything more.
    fn talk(one: &mut Side, two: &mut Side, now: Instant) -> Vec<Value> {
        let mut all = Vec::new();
        loop {
            one.desks.tick(now);
            two.desks.tick(now);
            let said: Vec<Value> = one
                .desks
                .out
                .drain(..)
                .chain(two.desks.out.drain(..))
                .collect();
            if said.is_empty() {
                return all;
            }
            for what in &said {
                one.desks.heard(what, now);
                two.desks.heard(what, now);
            }
            all.extend(said);
        }
    }

    fn code(side: &Side) -> String {
        let code = side.events().into_iter().find_map(|event| match event {
            Event::Code { code, .. } => Some(code),
            _ => None,
        });
        code.expect("shows a code")
    }

    fn pair(phone: &mut Side, computer: &mut Side, now: Instant) {
        computer.desks.host = true;
        phone.desks.ask(Ask::Reach("computer".into()), now);
        talk(phone, computer, now);
        assert_eq!(phone.events(), [Event::NeedsCode]);
        phone.desks.pair(&code(computer));
        talk(phone, computer, now);
        assert!(computer.events().contains(&Event::Came("phone".into())));
        assert_eq!(phone.events(), [Event::Shown(Box::default())]);
    }

    #[test]
    fn pairs_once_and_works_the_other() {
        let folder = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let mut phone = side("phone", folder.path());
        let mut computer = side("computer", folder.path());
        pair(&mut phone, &mut computer, now);

        phone.desks.ask(Ask::Order(Order::Next), now);
        let said = talk(&mut phone, &mut computer, now);
        assert_eq!(computer.events(), [Event::Order(Order::Next)]);
        // Nobody can read or repeat it.
        assert!(!said[0].to_string().contains("next"));
        computer.desks.heard(&said[0], now);
        assert!(computer.events().is_empty());

        let song = Shown {
            title: "Song".into(),
            ..Default::default()
        };
        computer.desks.ask(Ask::Show(Box::new(song.clone())), now);
        let later = now + Duration::from_secs(1);
        talk(&mut phone, &mut computer, later);
        assert_eq!(phone.events(), [Event::Shown(Box::new(song))]);

        // Both keep the key.
        phone.desks.ask(Ask::Leave, later);
        talk(&mut phone, &mut computer, later);
        assert_eq!(computer.events(), [Event::Empty]);
        let mut phone = side("phone", folder.path());
        let mut computer = side("computer", folder.path());
        computer.desks.host = true;
        phone.desks.ask(Ask::Reach("computer".into()), later);
        talk(&mut phone, &mut computer, later);
        assert_eq!(computer.events(), [Event::Came("phone".into())]);

        // It has to be paired again if only one of them forgot it.
        computer.desks.ask(Ask::Forget, later);
        computer.events();
        phone.events();
        phone.desks.ask(Ask::Reach("computer".into()), later);
        talk(&mut phone, &mut computer, later);
        assert_eq!(phone.events(), [Event::NeedsCode]);
        assert_eq!(code(&computer).len(), 6);
    }

    #[test]
    fn a_wrong_code_ends_the_code() {
        let folder = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let mut phone = side("phone", folder.path());
        let mut computer = side("computer", folder.path());
        computer.desks.host = true;
        phone.desks.ask(Ask::Reach("computer".into()), now);
        talk(&mut phone, &mut computer, now);
        let mut tries = 0;
        phone.events();
        loop {
            let right = code(&computer);
            let wrong = if right == "000000" {
                "000001"
            } else {
                "000000"
            };
            phone.desks.pair(wrong);
            talk(&mut phone, &mut computer, now);
            tries += 1;
            if phone.events() == [Event::Left] {
                break;
            }
        }
        assert_eq!(tries, MOST_CODES);
        assert!(computer.desks.partners.is_empty());
        // Not even with a new start.
        phone.desks.ask(Ask::Reach("computer".into()), now);
        talk(&mut phone, &mut computer, now);
        assert_eq!(phone.events(), [Event::Left]);
    }

    #[test]
    fn a_key_is_needed() {
        let folder = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let mut phone = side("phone", folder.path());
        let mut computer = side("computer", folder.path());
        pair(&mut phone, &mut computer, now);
        // Somebody who is in the account, but has only its name.
        let elsewhere = tempfile::tempdir().unwrap();
        let mut thief = side("phone", elsewhere.path());
        let partner = Partner {
            name: String::new(),
            key: random(),
        };
        thief.desks.partners.insert("computer".into(), partner);
        thief.desks.ask(Ask::Reach("computer".into()), now);
        thief.desks.ask(Ask::Order(Order::Next), now);
        talk(&mut thief, &mut computer, now);
        assert!(!computer.events().contains(&Event::Order(Order::Next)));
        assert_eq!(thief.events(), [Event::NeedsCode]);
    }

    #[test]
    fn notices_silence() {
        let folder = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let mut phone = side("phone", folder.path());
        let mut computer = side("computer", folder.path());
        pair(&mut phone, &mut computer, now);
        for second in (0..60).step_by(3) {
            talk(&mut phone, &mut computer, now + Duration::from_secs(second));
        }
        assert!(!phone.events().contains(&Event::Left));
        assert!(!computer.events().contains(&Event::Empty));
        let later = now + Duration::from_secs(90);
        phone.desks.tick(later);
        computer.desks.tick(later);
        assert_eq!(phone.events(), [Event::Left]);
        assert_eq!(computer.events(), [Event::Empty]);
    }

    #[test]
    fn keeps_every_pad_but_not_every_move() {
        let desk = |filter, echo| {
            let mut desk = Desk {
                filter,
                ..Default::default()
            };
            desk.pads[0] = echo;
            Order::Desk(desk)
        };
        let orders = vec![
            desk(0.1, false),
            desk(0.2, false),
            desk(0.2, true),
            desk(0.2, false),
        ];
        let kept = latest(orders);
        assert_eq!(kept, [desk(0.2, false), desk(0.2, true), desk(0.2, false)]);
    }
}
