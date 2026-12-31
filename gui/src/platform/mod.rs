//! What differs between desktop and Android. Both modules offer the same
//! functions.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub use android::*;

#[cfg(not(target_os = "android"))]
mod desktop;
#[cfg(not(target_os = "android"))]
pub use desktop::*;

/// Covers and songs that load leave memory behind that the C library keeps for
/// later. This gives it back once nothing was loaded for a while.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn tidy_soon() {
    extern "C" {
        fn malloc_trim(pad: usize) -> std::ffi::c_int;
    }
    const QUIET: std::time::Duration = std::time::Duration::from_secs(3);
    thread_local! {
        static TIMER: slint::Timer = slint::Timer::default();
    }
    TIMER.with(|timer| {
        // SAFETY: It may be called at any time and from any thread.
        timer.start(slint::TimerMode::SingleShot, QUIET, || unsafe {
            malloc_trim(0);
        });
    });
}

/// Other systems do this by themselves.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn tidy_soon() {}

/// Whether an address of a document on Android is below that of a folder. If
/// that cannot be told, it says yes.
#[cfg(any(test, target_os = "android"))]
fn is_document_in(place: &str, folder: &str) -> bool {
    let place = place.rsplit_once("/document/");
    let folder = folder.split_once("/tree/");
    let (Some((_, place)), Some((_, folder))) = (place, folder) else {
        return true;
    };
    let (place, folder) = (place.to_lowercase(), folder.to_lowercase());
    let folder = folder.split('/').next().unwrap_or_default();
    let rest = place.strip_prefix(folder);
    rest.is_some_and(|rest| rest.starts_with("%2f") || folder.ends_with("%3a"))
}

type SharedCallback = Rc<dyn Fn(String)>;

thread_local! {
    static ON_SHARED: RefCell<Option<SharedCallback>> = const { RefCell::new(None) };
}

/// Text from other apps that the UI has not taken yet.
static SHARED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Calls back on the UI thread with text shared by other apps, including what
/// started this one.
pub fn on_shared(received: impl Fn(String) + 'static) {
    ON_SHARED.set(Some(Rc::new(received)));
    take_shared();
}

fn take_shared() {
    let Some(received) = ON_SHARED.with_borrow(Clone::clone) else {
        return;
    };
    let texts = std::mem::take(&mut *SHARED.lock().unwrap_or_else(PoisonError::into_inner));
    texts.into_iter().for_each(|text| received(text));
}

/// Passes on text from another app. From any thread.
fn shared(text: String) {
    let mut waiting = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    waiting.push(text);
    drop(waiting);
    // Fails before the UI runs, which then takes the text itself.
    let _ = slint::invoke_from_event_loop(take_shared);
}

/// What the system shows about the player.
#[derive(Clone, Debug, PartialEq)]
pub struct NowPlaying {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u32,
    pub position_ms: u32,
    pub playing: bool,
    /// An image file.
    pub cover: Option<std::path::PathBuf>,
}

/// What the user wants from outside of the window. Comes from any thread.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[derive(Clone, Copy, Debug)]
pub enum Remote {
    Play,
    Pause,
    Next,
    Previous,
    Seek(u32),
    /// To one of the next songs.
    Jump(usize),
    /// Another app says something short.
    Duck(bool),
}

#[cfg(test)]
mod tests {
    use super::is_document_in;

    #[test]
    fn knows_what_is_in_a_folder() {
        let tree = "content://x/tree/primary%3AMusic";
        let song = format!("{tree}/document/primary%3AMusic%2FNew%2FSong.ogg");
        assert!(is_document_in(&song, tree));
        assert!(is_document_in(
            &song,
            "content://x/tree/primary%3AMusic%2Fnew"
        ));
        assert!(is_document_in(&song, "content://x/tree/primary%3A"));
        assert!(!is_document_in(
            &song,
            "content://x/tree/primary%3AMusic%2FNe"
        ));
        assert!(!is_document_in(&song, "content://x/tree/1234%3AMusic"));
        assert!(is_document_in("elsewhere", tree));
    }
}
