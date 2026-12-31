use zbus::object_server::SignalEmitter;
use zbus::{interface, ObjectServer};

use super::*;

const KEY: Key = Key {
    id: [1, 2, 3, 4, 5, 6, 7, 8],
    key: [9; 32],
};

#[test]
fn seals_with_a_key() {
    let sealed = seal_with(&KEY, b"token");
    assert_eq!(open_with(&KEY, &sealed).unwrap(), b"token");
    assert_ne!(sealed, seal_with(&KEY, b"token"));
    let mut damaged = sealed.clone();
    *damaged.last_mut().unwrap() ^= 1;
    assert_eq!(open_with(&KEY, &damaged), Err(Trouble::Lost));
    assert_eq!(open_with(&KEY, &sealed[..12]), Err(Trouble::Lost));
    assert_eq!(id_from(&hex(&KEY.id)), Some(KEY.id));
    assert_eq!(id_from("12"), None);
}

/// A keyring with room for one item, which it hands out as the
/// specification says.
#[derive(Default)]
struct Keyring {
    locked: bool,
    dismiss: bool,
    item: Option<(HashMap<String, String>, Vec<u8>)>,
}

type Shared = std::sync::Arc<Mutex<Keyring>>;

const HOME: &str = "/org/freedesktop/secrets/collection/login";
const ITEM: &str = "/org/freedesktop/secrets/collection/login/1";
const PROMPT: &str = "/org/freedesktop/secrets/prompt/1";

fn path(path: &'static str) -> OwnedObjectPath {
    ObjectPath::from_static_str_unchecked(path).into()
}

struct Root(Shared);
struct Collection(Shared);
struct Item(Shared);
struct Prompt(Shared);

#[interface(name = "org.freedesktop.Secret.Service")]
impl Root {
    fn open_session(&self, way: &str, _input: Value<'_>) -> (OwnedValue, OwnedObjectPath) {
        assert_eq!(way, "plain");
        let nothing = OwnedValue::try_from(Value::from("")).unwrap();
        (nothing, path("/org/freedesktop/secrets/session/1"))
    }

    fn search_items(
        &self,
        names: HashMap<String, String>,
    ) -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
        let keyring = self.0.lock().unwrap();
        let fits = keyring.item.as_ref().is_some_and(|(own, _)| {
            names
                .iter()
                .all(|(name, value)| own.get(name) == Some(value))
        });
        match (fits, keyring.locked) {
            (false, _) => (vec![], vec![]),
            (true, false) => (vec![path(ITEM)], vec![]),
            (true, true) => (vec![], vec![path(ITEM)]),
        }
    }

    fn unlock(&self, _items: Vec<OwnedObjectPath>) -> (Vec<OwnedObjectPath>, OwnedObjectPath) {
        (vec![], path(PROMPT))
    }

    fn read_alias(&self, _name: &str) -> OwnedObjectPath {
        path(HOME)
    }

    #[zbus(property)]
    fn collections(&self) -> Vec<OwnedObjectPath> {
        vec![path(HOME)]
    }
}

#[interface(name = "org.freedesktop.Secret.Collection")]
impl Collection {
    async fn create_item(
        &self,
        details: HashMap<String, OwnedValue>,
        secret: Wrapped,
        _replace: bool,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> (OwnedObjectPath, OwnedObjectPath) {
        let names = details["org.freedesktop.Secret.Item.Attributes"].clone();
        let names = HashMap::<String, String>::try_from(names).unwrap();
        self.0.lock().unwrap().item = Some((names, secret.2));
        server.at(ITEM, Item(self.0.clone())).await.unwrap();
        (path(ITEM), path("/"))
    }

    #[zbus(property)]
    fn locked(&self) -> bool {
        self.0.lock().unwrap().locked
    }
}

#[interface(name = "org.freedesktop.Secret.Item")]
impl Item {
    fn get_secret(&self, session: OwnedObjectPath) -> (Wrapped,) {
        let keyring = self.0.lock().unwrap();
        assert!(!keyring.locked);
        let key = keyring.item.as_ref().unwrap().1.clone();
        ((session, vec![], key, "application/octet-stream".into()),)
    }

    #[zbus(property)]
    fn attributes(&self) -> HashMap<String, String> {
        self.0.lock().unwrap().item.as_ref().unwrap().0.clone()
    }
}

#[interface(name = "org.freedesktop.Secret.Prompt")]
impl Prompt {
    async fn prompt(&self, _window: &str, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        let dismissed = {
            let mut keyring = self.0.lock().unwrap();
            keyring.locked = keyring.dismiss;
            keyring.dismiss
        };
        Self::completed(&emitter, dismissed, Value::from(""))
            .await
            .unwrap();
    }

    #[zbus(signal)]
    async fn completed(
        emitter: &SignalEmitter<'_>,
        dismissed: bool,
        result: Value<'_>,
    ) -> zbus::Result<()>;
}

/// Run it with `SPOTIPLAYER_TEST_BUS=1` below `dbus-run-session --config-file=…`,
/// with a configuration without any `servicedir`: otherwise the new bus starts
/// the real keyring of the user.
#[test]
#[ignore = "needs a bus of its own"]
fn talks_to_a_keyring() {
    // Never the keyring of the user.
    if std::env::var_os("SPOTIPLAYER_TEST_BUS").is_none() {
        return;
    }
    let forget = || {
        let mut state = state();
        state.keys.clear();
        (state.failed, state.refused) = (None, false);
    };
    let guard = SecretService;
    let wait = Duration::from_secs(5);
    assert!(guard.seal(b"token").is_err(), "nobody is there yet");
    forget();

    let ring = Shared::default();
    let _bus = zbus::block_on(async {
        let builder = connection::Builder::session().unwrap();
        let builder = builder.serve_at(ROOT, Root(ring.clone())).unwrap();
        let builder = builder.serve_at(HOME, Collection(ring.clone())).unwrap();
        let builder = builder.serve_at(PROMPT, Prompt(ring.clone())).unwrap();
        builder.name(SERVICE).unwrap().build().await.unwrap()
    });
    let sealed = guard.seal(b"token").unwrap();
    forget();
    assert_eq!(guard.open(&sealed, wait).unwrap(), b"token");
    // The same key again.
    forget();
    assert_eq!(guard.seal(b"").unwrap()[..ID], sealed[..ID]);

    let lock = |dismiss| {
        forget();
        let mut ring = ring.lock().unwrap();
        (ring.locked, ring.dismiss) = (true, dismiss);
    };
    // Sealing does not ask, opening does.
    lock(true);
    assert!(guard.seal(b"").is_err());
    let refused = guard.open(&sealed, wait);
    assert!(matches!(refused, Err(Trouble::Later(_))));
    assert!(state().refused);
    lock(false);
    assert_eq!(guard.open(&sealed, wait).unwrap(), b"token");

    // Gone for good, but only if nothing is locked.
    forget();
    ring.lock().unwrap().item = None;
    assert_eq!(guard.open(&sealed, wait), Err(Trouble::Lost));
    lock(false);
    assert!(matches!(guard.open(&sealed, wait), Err(Trouble::Later(_))));
}
