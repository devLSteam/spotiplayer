//! Keeps sign-ins in files that only this user on this device can open. What
//! seals them comes from the system: the Secret Service on Linux, DPAPI on
//! Windows, the Keystore on Android. Without it they stay in plain files with
//! permissions for the user only. All blocking.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde::{de::DeserializeOwned, Serialize};

use crate::{Error, Result};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod windows;

/// What sealed files begin with.
const MARK: &[u8] = b"spotiplayer sealed 1\n";
/// How long to wait for the system, unless somebody said otherwise.
const PATIENCE: Duration = Duration::from_secs(3);
/// How long another process may hold a sign-in.
const HELD: Duration = Duration::from_secs(10);

/// Why something sealed cannot be opened.
#[derive(Debug, PartialEq)]
pub enum Trouble {
    /// It may work later, for example once the keyring is unlocked.
    Later(String),
    /// It is damaged, or its key is gone.
    Lost,
}

/// What the system offers to protect a few bytes.
pub trait Guard: Send + Sync {
    /// Never asks the user anything.
    fn seal(&self, plain: &[u8]) -> std::result::Result<Vec<u8>, String>;
    /// May ask the user to unlock, but comes back after about `patience`.
    fn open(&self, sealed: &[u8], patience: Duration) -> std::result::Result<Vec<u8>, Trouble>;
}

static GUARD: OnceLock<Arc<dyn Guard>> = OnceLock::new();

/// Seals all sign-ins from now on. The demo and tests never call this, so they
/// leave the keyring of the user alone.
pub fn protect(guard: Arc<dyn Guard>) {
    let _ = GUARD.set(guard);
}

/// Like [`protect`], with what this computer has.
pub fn protect_with_system() {
    #[cfg(target_os = "linux")]
    protect(Arc::new(linux::SecretService));
    #[cfg(windows)]
    protect(Arc::new(windows::DataProtection));
}

/// One sign-in. `path` names the plain file; the sealed one lies next to it
/// and ends with `.sealed`.
pub struct Secret {
    path: PathBuf,
    guard: Option<Arc<dyn Guard>>,
    /// The sealed file turned out to be of no use.
    lost: AtomicBool,
}

impl Secret {
    pub fn new(path: PathBuf) -> Self {
        Self::with(path, GUARD.get().cloned())
    }

    pub(crate) fn with(path: PathBuf, guard: Option<Arc<dyn Guard>>) -> Self {
        Self {
            path,
            guard,
            lost: AtomicBool::new(false),
        }
    }

    fn sealed(&self) -> PathBuf {
        self.path.with_extension("sealed")
    }

    /// Whether there is something to load, without opening it: this is quick
    /// and never asks the user.
    pub fn exists<T: DeserializeOwned>(&self) -> bool {
        let sealed = !self.lost.load(Ordering::Relaxed) && self.sealed().exists();
        sealed || matches!(self.plain::<T>(), Ok(Some(_)))
    }

    /// `None` if there is none, or none that could ever be read. An error means
    /// that it is there but cannot be read now: nobody was signed out.
    pub fn load<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        self.hold().load(PATIENCE)
    }

    pub fn save(&self, secret: &impl Serialize) -> Result<()> {
        self.hold().save(secret)
    }

    pub fn remove(&self) -> Result<()> {
        let _held = self.hold();
        for path in [self.sealed(), self.path.clone()] {
            match std::fs::remove_file(path) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Keeps other processes away until it is dropped, for example while a
    /// token is renewed. Do not use the secret itself meanwhile.
    pub fn hold(&self) -> Held<'_> {
        Held {
            secret: self,
            _lock: self.lock(),
        }
    }

    /// Gives up after a while, as a hanging process must not stop this one.
    fn lock(&self) -> Option<File> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        // Without the folder there is nothing to protect yet.
        let file = options.open(self.path.with_extension("lock")).ok()?;
        let until = Instant::now() + HELD;
        loop {
            match fs4::FileExt::try_lock(&file) {
                Ok(()) => return Some(file),
                Err(fs4::TryLockError::WouldBlock) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => return None,
            }
        }
    }

    /// `None` as well if it is damaged.
    fn plain<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        Ok(read(&self.path)?.and_then(|bytes| serde_json::from_slice(&bytes).ok()))
    }

    /// Seals and makes sure that it can be opened again before it takes the
    /// place of the old file. The inner error is that of the system's storage.
    fn seal(&self, plain: &[u8]) -> Result<std::result::Result<(), String>> {
        let Some(guard) = &self.guard else {
            return Ok(Err("not used here".into()));
        };
        let sealed = match guard.seal(plain) {
            Ok(sealed) => sealed,
            Err(why) => return Ok(Err(why)),
        };
        let new = self.path.with_extension("keep");
        write(&new, &[MARK, &sealed].concat())?;
        let again = read(&new)?.unwrap_or_default();
        let again = again.strip_prefix(MARK).unwrap_or_default();
        if guard.open(again, PATIENCE).ok().as_deref() != Some(plain) {
            std::fs::remove_file(&new)?;
            return Ok(Err("it does not give back what it got".into()));
        }
        std::fs::rename(new, self.sealed())?;
        self.lost.store(false, Ordering::Relaxed);
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(Ok(())),
        }
    }
}

/// A secret that no other process touches.
pub struct Held<'a> {
    secret: &'a Secret,
    _lock: Option<File>,
}

impl Held<'_> {
    /// See [`Secret::load`]. The user has about `patience` to unlock the keyring.
    pub fn load<T: DeserializeOwned>(&self, patience: Duration) -> Result<Option<T>> {
        let secret = self.secret;
        // A plain file is always newer: from before the update, or from when
        // the system's storage was not there.
        if let Some(bytes) = read(&secret.path)? {
            if let Ok(found) = serde_json::from_slice(&bytes) {
                match secret.seal(&bytes) {
                    Ok(Ok(())) => {}
                    Ok(Err(why)) => stays_plain(&why),
                    Err(e) => stays_plain(&e.to_string()),
                }
                return Ok(Some(found));
            }
        }
        let Some(bytes) = read(&secret.sealed())? else {
            return Ok(None);
        };
        let opened = match (bytes.strip_prefix(MARK), &secret.guard) {
            (None, _) => Err(Trouble::Lost),
            (_, None) => Err(Trouble::Later("not used here".into())),
            (Some(sealed), Some(guard)) => guard.open(sealed, patience),
        };
        let found = opened.and_then(|plain| {
            // The error would quote the contents.
            serde_json::from_slice(&plain).map_err(|_| Trouble::Lost)
        });
        match found {
            Ok(found) => Ok(Some(found)),
            Err(Trouble::Lost) => {
                log::warn!("a sign-in is damaged or its key is gone");
                secret.lost.store(true, Ordering::Relaxed);
                Ok(None)
            }
            Err(Trouble::Later(why)) => {
                static SAID: AtomicBool = AtomicBool::new(false);
                let why = format!("The system's key storage cannot be read now: {why}");
                if !SAID.swap(true, Ordering::Relaxed) {
                    log::warn!("{why}");
                }
                Err(Error::Other(why))
            }
        }
    }

    pub fn save(&self, what: &impl Serialize) -> Result<()> {
        let secret = self.secret;
        if let Some(parent) = secret.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let plain = serde_json::to_vec(what).map_err(|e| Error::Other(e.to_string()))?;
        if let Err(why) = secret.seal(&plain)? {
            stays_plain(&why);
            let new = secret.path.with_extension("keep");
            write(&new, &plain)?;
            std::fs::rename(new, &secret.path)?;
        }
        Ok(())
    }
}

/// Says so once, and only if it should have been protected.
fn stays_plain(why: &str) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if GUARD.get().is_some() && !SAID.swap(true, Ordering::Relaxed) {
        log::warn!("sign-ins stay in files, without the system's key storage: {why}");
    }
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Writes a file that only the user may read.
fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    // `mode` only applies to new files; tighten existing ones too.
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    file.write_all(bytes)?;
    // The old file is removed next.
    Ok(file.sync_all()?)
}
