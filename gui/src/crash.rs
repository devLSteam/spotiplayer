//! Keeps where the app failed, so that the developers can be told about it at
//! the next start if the user lets them. See `notes/usage.md`.

use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::thread;

use serde::{Deserialize, Serialize};
use spotiplayer_core::cloud::{self, Crash};

use crate::platform;

/// More at once are most likely the same.
const MOST: usize = 5;
/// What Rust itself says. The rest of such a text may have names of songs or
/// files in it, so only this much of it is kept.
const KNOWN: [&str; 11] = [
    "called `Option::unwrap()` on a `None` value",
    "called `Result::unwrap()` on an `Err` value",
    "index out of bounds",
    "byte index",
    "range start index",
    "range end index",
    "slice index",
    "attempt to",
    "already borrowed",
    "already mutably borrowed",
    "RefCell already",
];

static FILE: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Kept {
    app: String,
    fatal: bool,
    place: String,
    reason: String,
}

fn path() -> PathBuf {
    platform::settings_path().with_file_name("crashes.json")
}

/// Without the folders of the computer that built the app.
fn short(file: &str) -> String {
    let parts: Vec<&str> = file.split(['/', '\\']).collect();
    parts[parts.len().saturating_sub(4)..].join("/")
}

/// `fixed` is written in the code like this, `made` was put together.
fn reason(fixed: Option<&str>, made: Option<&str>) -> String {
    if let Some(text) = fixed {
        return text.chars().take(200).collect();
    }
    let made = made.unwrap_or_default();
    let known = KNOWN.iter().find(|known| made.starts_with(**known));
    known.map_or_else(|| "other".into(), |known| (*known).into())
}

fn load(path: &Path) -> Vec<Kept> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn add(path: &Path, crash: Kept) {
    let mut all = load(path);
    if all.len() < MOST && !all.contains(&crash) {
        all.push(crash);
        if let Ok(text) = serde_json::to_vec(&all) {
            let _ = std::fs::write(path, text);
        }
    }
}

fn describe(info: &PanicHookInfo, fatal: bool) -> Option<Kept> {
    let at = info.location()?;
    let payload = info.payload();
    let fixed = payload.downcast_ref::<&'static str>().copied();
    let made = payload.downcast_ref::<String>().map(String::as_str);
    Some(Kept {
        app: env!("CARGO_PKG_VERSION").into(),
        fatal,
        place: format!("{}:{}", short(at.file()), at.line()),
        reason: reason(fixed, made),
    })
}

/// Call on the thread of the window; without it, the app ends.
pub fn watch() {
    // Developers see it anyway.
    if cfg!(debug_assertions) {
        return;
    }
    let window = thread::current().id();
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        before(info);
        if let Some(crash) = describe(info, thread::current().id() == window) {
            let _one = FILE.lock().unwrap_or_else(PoisonError::into_inner);
            add(&path(), crash);
        }
    }));
}

/// Tells about all that was kept. Blocking.
pub fn send() {
    let kept = {
        let _one = FILE.lock().unwrap_or_else(PoisonError::into_inner);
        load(&path())
    };
    if kept.is_empty() {
        return;
    }
    for kept in kept {
        let crash = Crash {
            app: kept.app,
            fatal: kept.fatal,
            place: kept.place,
            reason: kept.reason,
        };
        if let Err(e) = cloud::report_crash(&crash) {
            // Later again.
            return log::info!("cannot report a crash: {e}");
        }
    }
    forget();
}

pub fn forget() {
    let _one = FILE.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = std::fs::remove_file(path());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_nothing_about_the_user() {
        let made = "byte index 3 is out of bounds of `Secret Song`";
        assert_eq!(reason(None, Some(made)), "byte index");
        assert_eq!(reason(None, Some("no file /home/ada/x.ogg")), "other");
        assert_eq!(reason(Some("only gone"), None), "only gone");
        assert_eq!(
            short("/home/ada/.cargo/registry/src/index/slint-1.19/src/a.rs"),
            "index/slint-1.19/src/a.rs"
        );
        assert_eq!(short("gui\\src\\menu.rs"), "gui/src/menu.rs");
    }

    #[test]
    fn keeps_each_once_and_not_too_many() {
        let dir = std::env::temp_dir().join(format!("crash-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("crashes.json");
        let crash = |line: usize| Kept {
            app: "1.0.0".into(),
            fatal: true,
            place: format!("gui/src/menu.rs:{line}"),
            reason: "other".into(),
        };
        add(&path, crash(1));
        add(&path, crash(1));
        assert_eq!(load(&path), [crash(1)]);
        (2..20).for_each(|line| add(&path, crash(line)));
        assert_eq!(load(&path).len(), MOST);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
