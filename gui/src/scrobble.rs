//! Scrobbling to ListenBrainz, if the user pasted a token. The token and what
//! waits to be sent stay on this device: they are not part of the settings,
//! of syncing or of backups. See `notes/apps.md`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Timer, TimerMode, Weak};
use spotiplayer_core::browse::Kind;
use spotiplayer_core::listenbrainz::{self as api, Counter, Listen, Outcome, Queue};
use spotiplayer_core::local;
use spotiplayer_core::vault::Secret;
use spotiplayer_player::{Context, Item};

use crate::account::now;
use crate::{demo, drama, library, platform, playback, private, usage, App, Scrobble};

const TOKEN_FILE: &str = "listenbrainz.json";
const QUEUE_FILE: &str = "scrobbles.json";
/// How often the time of the song that plays is looked at.
const GLANCE: Duration = Duration::from_secs(10);
/// The longest it sleeps while something waits, as a private session ends by
/// itself.
const NAP: Duration = Duration::from_secs(60);

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Account {
    token: String,
    user: String,
    /// The server no longer takes the token.
    denied: bool,
}

impl Account {
    fn works(&self) -> bool {
        !self.token.is_empty() && !self.denied
    }
}

enum Message {
    Connect(String),
    Remove,
    Playing(Listen),
    Listened(Listen),
}

static SENDER: OnceLock<Sender<Message>> = OnceLock::new();

thread_local! {
    static COUNTER: RefCell<Counter> = RefCell::default();
    static TICK: Timer = Timer::default();
}

fn send(message: Message) {
    if let Some(sender) = SENDER.get() {
        let _ = sender.send(message);
    }
}

/// Songs only: no podcasts, episodes, audiobooks or audio dramas.
fn listen(item: &Item, context: &Context) -> Option<Listen> {
    let song = local::is_local(&item.uri) || Kind::of(&item.uri) == Some(Kind::Track);
    if !song || item.spoken || item.title.is_empty() || item.artist.is_empty() {
        return None;
    }
    let album = library::links(&item.uri).and_then(|links| links.album);
    let told = drama::tells(&context.uri, &item.uri)
        || drama::is(&context.uri, &item.artist)
        || album.is_some_and(|album| drama::is(&album.uri, &item.artist));
    (!told).then(|| Listen {
        listened_at: 0,
        artist: item.artist.clone(),
        title: item.title.clone(),
        album: item.album.clone(),
        duration_ms: item.duration_ms,
        uri: item.uri.clone(),
    })
}

/// This song plays now.
pub fn playing(item: &Item, context: &Context) {
    if SENDER.get().is_none() || private::active() {
        return;
    }
    if let Some(listen) = listen(item, context) {
        if COUNTER.with_borrow_mut(|counter| counter.begins(&item.uri, now())) {
            send(Message::Playing(listen));
        }
    }
}

/// This was heard for `ms` more. `over` if something else plays now.
pub fn heard(item: &Item, context: &Context, ms: u64, over: bool) {
    if SENDER.get().is_none() || private::active() {
        return;
    }
    let listened = listen(item, context).and_then(|listen| {
        let at = COUNTER
            .with_borrow_mut(|counter| counter.heard(&item.uri, item.duration_ms, ms, now()));
        at.map(|listened_at| Listen {
            listened_at,
            ..listen
        })
    });
    if over {
        COUNTER.with_borrow_mut(Counter::over);
    }
    if let Some(listen) = listened {
        if TICK.with(Timer::running) {
            usage::used("listenbrainz");
        }
        send(Message::Listened(listen));
    }
}

fn load<T: DeserializeOwned + Default>(path: &Path) -> T {
    let bytes = std::fs::read(path).ok();
    bytes
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save(path: &Path, value: &impl Serialize) {
    let write = || -> std::io::Result<()> {
        let new = path.with_extension("new");
        std::fs::write(&new, serde_json::to_vec(value)?)?;
        std::fs::rename(new, path)
    };
    if let Err(e) = write() {
        log::warn!("cannot keep the scrobbles: {e}");
    }
}

/// Owns the token and the queue, on a thread of its own.
struct Worker {
    app: Weak<App>,
    secret: Secret,
    /// The token is there, but the system does not hand it out yet.
    locked: bool,
    queue_file: PathBuf,
    account: Account,
    queue: Queue,
    /// No request before, as the server asks.
    limit: Instant,
    /// The queue waits until then after a failure.
    retry: Instant,
}

impl Worker {
    fn show(&self, note: &'static str) {
        let user = self.account.user.clone();
        let denied = self.account.denied;
        let on = self.account.works() || self.locked;
        let _ = self.app.upgrade_in_event_loop(move |app| {
            let scrobble = app.global::<Scrobble>();
            scrobble.set_user(user.as_str().into());
            scrobble.set_denied(denied);
            scrobble.set_note(note.into());
            scrobble.set_busy(false);
            watch(on);
        });
    }

    fn keep(&self) {
        if let Err(e) = self.secret.save(&self.account) {
            log::warn!("cannot keep the ListenBrainz token: {e}");
        }
    }

    fn unlock(&mut self) {
        match self.secret.load() {
            Ok(account) => {
                self.account = account.unwrap_or_default();
                self.locked = false;
            }
            Err(e) => {
                log::info!("cannot read the ListenBrainz token yet: {e}");
                self.locked = true;
            }
        }
        self.show("");
    }

    fn connect(&mut self, token: String) {
        match api::validate(&token) {
            Ok(Some(user)) => {
                self.account = Account {
                    token,
                    user,
                    denied: false,
                };
                self.locked = false;
                self.keep();
                self.retry = Instant::now();
                self.show("");
                let _ = self
                    .app
                    .upgrade_in_event_loop(|_| usage::used("listenbrainz"));
            }
            Ok(None) => self.show("This token is not valid"),
            Err(e) => {
                log::warn!("cannot check the ListenBrainz token: {e}");
                self.show("Cannot reach ListenBrainz");
            }
        }
    }

    fn deny(&mut self) {
        self.account.denied = true;
        self.keep();
        self.show("");
    }

    fn take(&mut self, message: Message) {
        if self.locked && matches!(message, Message::Playing(_) | Message::Listened(_)) {
            self.unlock();
        }
        match message {
            Message::Connect(token) => self.connect(token),
            Message::Remove => {
                self.account = Account::default();
                self.queue = Queue::default();
                self.locked = false;
                if let Err(e) = self.secret.remove() {
                    log::warn!("cannot remove the ListenBrainz token: {e}");
                }
                let _ = std::fs::remove_file(&self.queue_file);
                self.show("");
            }
            Message::Playing(listen) => {
                if !self.account.works() || Instant::now() < self.limit {
                    return;
                }
                let outcome = api::submit_playing_now(&self.account.token, &listen);
                self.limit = Instant::now() + api::PACE;
                match outcome {
                    Outcome::Denied => self.deny(),
                    Outcome::Sent(wait) | Outcome::Limited(wait) => {
                        self.limit = Instant::now() + wait;
                        // The network is back.
                        if matches!(outcome, Outcome::Sent(_)) {
                            self.retry = self.limit;
                        }
                    }
                    Outcome::Rejected | Outcome::Failed => {}
                }
            }
            Message::Listened(listen) => {
                // Also kept while the token is denied, for the next one.
                if self.locked || !self.account.token.is_empty() {
                    self.queue.add(listen);
                    save(&self.queue_file, &self.queue);
                }
            }
        }
    }

    /// How long until the queue may be sent, or `None` if there is nothing to do.
    fn due(&self) -> Option<Duration> {
        if !self.account.works() || self.queue.listens.is_empty() {
            None
        } else if private::active() {
            Some(NAP)
        } else {
            let next = self.limit.max(self.retry);
            Some(next.saturating_duration_since(Instant::now()).min(NAP))
        }
    }

    fn flush(&mut self) {
        let batch = self.queue.batch();
        let sent = batch.len();
        let outcome = api::submit(&self.account.token, batch);
        let wait = self.queue.done(sent, outcome);
        save(&self.queue_file, &self.queue);
        match outcome {
            Outcome::Failed => self.retry = Instant::now() + wait,
            Outcome::Denied => self.deny(),
            _ => self.limit = Instant::now() + wait,
        }
    }

    fn run(mut self, messages: &mpsc::Receiver<Message>) {
        self.unlock();
        loop {
            let message = match self.due() {
                Some(wait) => messages.recv_timeout(wait),
                None => messages.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match message {
                Ok(message) => self.take(message),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if self.due().is_some_and(|wait| wait.is_zero()) {
                self.flush();
            }
        }
    }
}

/// Counts the time of a song also while nothing happens to it.
fn watch(on: bool) {
    TICK.with(|tick| {
        if on {
            tick.start(TimerMode::Repeated, GLANCE, playback::count_heard);
        } else {
            tick.stop();
        }
    });
}

pub fn connect(app: &App) {
    // The demo sends nothing.
    if demo::active() {
        return;
    }
    let folder = platform::settings_path();
    let token_file = folder.with_file_name(TOKEN_FILE);
    let queue_file = folder.with_file_name(QUEUE_FILE);
    let worker = Worker {
        app: app.as_weak(),
        account: Account::default(),
        locked: false,
        queue: load(&queue_file),
        secret: Secret::new(token_file),
        queue_file,
        limit: Instant::now(),
        retry: Instant::now(),
    };
    let (sender, messages) = mpsc::channel();
    let thread = std::thread::Builder::new().name("scrobble".into());
    if let Err(e) = thread.spawn(move || worker.run(&messages)) {
        log::warn!("cannot scrobble: {e}");
        return;
    }
    let _ = SENDER.set(sender);
    let scrobble = app.global::<Scrobble>();
    let weak = app.as_weak();
    scrobble.on_connect(move |token| {
        let token = token.trim();
        if let Some(app) = weak.upgrade().filter(|_| !token.is_empty()) {
            app.global::<Scrobble>().set_busy(true);
            send(Message::Connect(token.into()));
        }
    });
    scrobble.on_remove(|| {
        COUNTER.with_borrow_mut(Counter::over);
        send(Message::Remove);
    });
}
