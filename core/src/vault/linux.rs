//! The Secret Service (GNOME Keyring, KWallet, KeePassXC) keeps a random key;
//! what is sealed with it lies in files. Each key has a name, so two processes
//! may make one at the same time and both stay good.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use futures_util::StreamExt;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{connection, Connection, Proxy};

use super::{Guard, Trouble, PATIENCE};

const SERVICE: &str = "org.freedesktop.secrets";
const ROOT: &str = "/org/freedesktop/secrets";
const APP: &str = "spotiplayer";
const ID: usize = 8;
const NONCE: usize = 12;
/// How long a single answer may take.
const ANSWER: Duration = Duration::from_secs(10);
/// How long not to look for a storage that was not there.
const PAUSE: Duration = Duration::from_secs(300);

pub struct SecretService;

#[derive(Clone)]
struct Key {
    id: [u8; ID],
    key: [u8; 32],
}

struct State {
    keys: Vec<Key>,
    /// A thread talks to the service. It goes on when nobody waits any more,
    /// as the user may still unlock the keyring.
    busy: bool,
    /// The user was asked to unlock and refused.
    refused: bool,
    trouble: Option<Trouble>,
    /// When there was no key to seal with.
    failed: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State {
    keys: Vec::new(),
    busy: false,
    refused: false,
    trouble: None,
    failed: None,
});
static DONE: Condvar = Condvar::new();

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn later(why: impl ToString) -> Trouble {
    Trouble::Later(why.to_string())
}

/// The key with this name, or any to seal with.
fn key(id: Option<[u8; ID]>, patience: Duration) -> Result<Key, Trouble> {
    let until = Instant::now() + patience;
    let mut state = state();
    let mut asked = false;
    loop {
        let known = state
            .keys
            .iter()
            .find(|key| id.is_none_or(|id| key.id == id));
        if let Some(key) = known {
            return Ok(key.clone());
        }
        if !state.busy {
            if asked {
                return Err(state.trouble.take().unwrap_or_else(|| later("no answer")));
            }
            asked = true;
            (state.busy, state.trouble) = (true, None);
            let may_ask = !state.refused;
            std::thread::spawn(move || {
                let found = zbus::block_on(fetch(id, may_ask));
                let mut state = self::state();
                state.busy = false;
                match found {
                    Ok(key) => state.keys.push(key),
                    Err(trouble) => state.trouble = Some(trouble),
                }
                DONE.notify_all();
            });
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(later("it is locked or does not answer"));
        }
        let waited = DONE.wait_timeout(state, left);
        state = waited.unwrap_or_else(PoisonError::into_inner).0;
    }
}

impl Guard for SecretService {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String> {
        if state().failed.is_some_and(|at| at.elapsed() < PAUSE) {
            return Err("there was none a moment ago".into());
        }
        let key = key(None, PATIENCE).map_err(|trouble| {
            state().failed = Some(Instant::now());
            match trouble {
                Trouble::Later(why) => why,
                Trouble::Lost => "no key".into(),
            }
        })?;
        Ok(seal_with(&key, plain))
    }

    fn open(&self, sealed: &[u8], patience: Duration) -> Result<Vec<u8>, Trouble> {
        let id = sealed.first_chunk::<ID>().ok_or(Trouble::Lost)?;
        open_with(&key(Some(*id), patience)?, sealed)
    }
}

fn seal_with(key: &Key, plain: &[u8]) -> Vec<u8> {
    let nonce: [u8; NONCE] = rand::random();
    let cipher = ChaCha20Poly1305::new(&key.key.into());
    let sealed = cipher.encrypt(Nonce::from_slice(&nonce), plain);
    let sealed = sealed.expect("only fails for gigabytes");
    [&key.id[..], &nonce, &sealed].concat()
}

fn open_with(key: &Key, sealed: &[u8]) -> Result<Vec<u8>, Trouble> {
    let rest = sealed.get(ID..).unwrap_or_default();
    let (nonce, sealed) = rest.split_at_checked(NONCE).ok_or(Trouble::Lost)?;
    let cipher = ChaCha20Poly1305::new(&key.key.into());
    let plain = cipher.decrypt(Nonce::from_slice(nonce), sealed);
    plain.map_err(|_| Trouble::Lost)
}

/// Session, parameters, value and type, as the service wants them.
type Wrapped = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

struct Service {
    bus: Connection,
    session: OwnedObjectPath,
}

fn hex(id: &[u8]) -> String {
    id.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn id_from(text: &str) -> Option<[u8; ID]> {
    let number = u64::from_str_radix(text, 16).ok()?;
    (text.len() == 2 * ID).then(|| number.to_be_bytes())
}

impl Service {
    async fn connect() -> zbus::Result<Self> {
        let builder = connection::Builder::session()?.method_timeout(ANSWER);
        let mut service = Self {
            bus: builder.build().await?,
            session: ObjectPath::from_static_str_unchecked("/").into(),
        };
        // Only programs of this user hear what goes over the bus.
        let (_, session): (OwnedValue, OwnedObjectPath) = service
            .root()
            .await?
            .call("OpenSession", &("plain", Value::from("")))
            .await?;
        service.session = session;
        Ok(service)
    }

    async fn at<'a>(&self, path: &'a str, interface: &'a str) -> zbus::Result<Proxy<'a>> {
        Proxy::new(&self.bus, SERVICE, path, interface).await
    }

    async fn root(&self) -> zbus::Result<Proxy<'static>> {
        self.at(ROOT, "org.freedesktop.Secret.Service").await
    }

    async fn is_locked(&self, collection: &str) -> zbus::Result<bool> {
        let collection = self.at(collection, "org.freedesktop.Secret.Collection");
        collection.await?.get_property("Locked").await
    }

    /// The collection for new keys, if there is one that is open.
    async fn collection(&self) -> Result<OwnedObjectPath, Trouble> {
        let root = self.root().await.map_err(later)?;
        let asked = root.call("ReadAlias", &("default",)).await;
        let found: OwnedObjectPath = asked.map_err(later)?;
        if found.as_str() == "/" {
            return Err(later("there is no keyring"));
        }
        match self.is_locked(found.as_str()).await.map_err(later)? {
            true => Err(later("the keyring is locked")),
            false => Ok(found),
        }
    }

    /// Whether everything could be searched. Some do not mention what is in
    /// locked collections.
    async fn all_open(&self) -> zbus::Result<bool> {
        let all: Vec<OwnedObjectPath> = self.root().await?.get_property("Collections").await?;
        for collection in &all {
            if self.is_locked(collection.as_str()).await? {
                return Ok(false);
            }
        }
        Ok(!all.is_empty())
    }

    async fn read(&self, item: &str) -> Result<Key, Trouble> {
        let item = self.at(item, "org.freedesktop.Secret.Item");
        let item = item.await.map_err(later)?;
        let names = item.get_property::<HashMap<String, String>>("Attributes");
        let names = names.await.map_err(later)?;
        let id = names.get("id").and_then(|id| id_from(id));
        let (secret,): (Wrapped,) = item
            .call("GetSecret", &(&self.session,))
            .await
            .map_err(later)?;
        let key = <[u8; 32]>::try_from(secret.2).ok();
        id.zip(key)
            .map(|(id, key)| Key { id, key })
            .ok_or(Trouble::Lost)
    }

    async fn unlock(&self, item: &OwnedObjectPath, may_ask: bool) -> Result<(), Trouble> {
        let root = self.root().await.map_err(later)?;
        let asked = root.call("Unlock", &(vec![item],)).await;
        let (_, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = asked.map_err(later)?;
        if prompt.as_str() == "/" {
            return Ok(());
        }
        if !may_ask {
            return Err(later("the keyring is locked"));
        }
        let prompt = self.at(prompt.as_str(), "org.freedesktop.Secret.Prompt");
        let prompt = prompt.await.map_err(later)?;
        let mut answers = prompt.receive_signal("Completed").await.map_err(later)?;
        prompt
            .call::<_, _, ()>("Prompt", &("",))
            .await
            .map_err(later)?;
        let answer = answers.next().await.ok_or_else(|| later("no answer"))?;
        let (dismissed, _): (bool, OwnedValue) = answer.body().deserialize().map_err(later)?;
        if dismissed {
            state().refused = true;
            return Err(later("the keyring stays locked"));
        }
        Ok(())
    }

    async fn create(&self) -> Result<Key, Trouble> {
        let collection = self.collection().await?;
        let (id, key): ([u8; ID], [u8; 32]) = (rand::random(), rand::random());
        let id = hex(&id);
        let names = HashMap::from([("application", APP), ("id", id.as_str())]);
        let details = HashMap::from([
            ("org.freedesktop.Secret.Item.Label", Value::from(APP)),
            ("org.freedesktop.Secret.Item.Attributes", Value::from(names)),
        ]);
        let none: &[u8] = &[];
        let secret = (&self.session, none, &key[..], "application/octet-stream");
        let collection = self
            .at(collection.as_str(), "org.freedesktop.Secret.Collection")
            .await
            .map_err(later)?;
        let wanted = (details, secret, false);
        let made = collection.call("CreateItem", &wanted).await;
        let (item, _): (OwnedObjectPath, OwnedObjectPath) = made.map_err(later)?;
        if item.as_str() == "/" {
            return Err(later("the keyring asks before it keeps something"));
        }
        // What the service really kept.
        let kept = self.read(item.as_str()).await?;
        match kept.key == key {
            true => Ok(kept),
            false => Err(later("the keyring did not keep the key")),
        }
    }
}

async fn fetch(id: Option<[u8; ID]>, may_ask: bool) -> Result<Key, Trouble> {
    let service = Service::connect().await.map_err(later)?;
    let name = id.map(|id| hex(&id));
    let mut names = HashMap::from([("application", APP)]);
    if let Some(name) = &name {
        names.insert("id", name);
    }
    let root = service.root().await.map_err(later)?;
    let found = root.call("SearchItems", &(names,)).await;
    let (open, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = found.map_err(later)?;
    if let Some(item) = open.first() {
        return service.read(item.as_str()).await;
    }
    match (id, locked.first()) {
        (None, Some(_)) => Err(later("the keyring is locked")),
        (None, None) => service.create().await,
        (Some(_), Some(item)) => {
            service.unlock(item, may_ask).await?;
            service.read(item.as_str()).await
        }
        (Some(_), None) => match service.all_open().await.map_err(later)? {
            true => Err(Trouble::Lost),
            false => Err(later("the keyring is locked")),
        },
    }
}

#[cfg(test)]
mod tests;
