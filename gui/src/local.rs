//! The files of the user that playlists contain, in a folder they choose. It
//! is read in the background; playing waits for that.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use spotiplayer_core::local::{self, Files, EXTENSIONS};

use crate::platform;

/// How long playing waits until the folder was read.
const PATIENCE: Duration = Duration::from_secs(10);
/// Files may be added at any time, but reading them all takes a while.
const AGAIN: Duration = Duration::from_secs(60);

struct Folder {
    path: Option<PathBuf>,
    files: Arc<Files<String>>,
    reading: bool,
    /// When it was read the last time.
    at: Option<Instant>,
}

static FOLDER: Mutex<Option<Folder>> = Mutex::new(None);
static READ: Condvar = Condvar::new();

fn folder() -> MutexGuard<'static, Option<Folder>> {
    FOLDER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Takes the folder from the settings.
pub fn set_folder(path: Option<&Path>) {
    let mut folder = folder();
    if folder.as_ref().map(|folder| folder.path.as_deref()) == Some(path) {
        return;
    }
    *folder = Some(Folder {
        path: path.map(Path::to_path_buf),
        files: Arc::default(),
        reading: false,
        at: None,
    });
    begin(&mut folder);
}

/// Reads the folder, unless that is going on.
fn begin(folder: &mut Option<Folder>) {
    let Some(folder) = folder.as_mut().filter(|folder| !folder.reading) else {
        return;
    };
    let Some(path) = folder.path.clone() else {
        return;
    };
    folder.reading = true;
    std::thread::spawn(move || {
        let files = Arc::new(read(&path));
        let mut folder = self::folder();
        // The user may have chosen another one meanwhile.
        if let Some(folder) = folder.as_mut().filter(|f| f.path.as_ref() == Some(&path)) {
            folder.files = files;
            folder.reading = false;
            folder.at = Some(Instant::now());
        }
        READ.notify_all();
    });
}

fn read(path: &Path) -> Files<String> {
    let mut files = Files::default();
    let found = platform::files_in(path).unwrap_or_else(|e| {
        // The rest of the error may have the path.
        log::warn!("cannot read the folder with local files: {}", e.kind());
        Vec::new()
    });
    for (place, name) in found {
        let kind = name.rsplit_once('.').map(|(_, kind)| kind.to_lowercase());
        if !kind.is_some_and(|kind| EXTENSIONS.contains(&kind.as_str())) {
            continue;
        }
        let file = platform::open_file(&place).ok();
        if let Some(about) = file.and_then(|file| local::read(file, &name)) {
            files.insert(about, place);
        }
    }
    files
}

/// Whether this is a file of the user that is not in the folder. Looks again
/// for the next time if so. `false` while nobody knows.
pub fn is_missing(uri: &str) -> bool {
    if !local::is_local(uri) {
        return false;
    }
    let mut folder = folder();
    let Some(known) = folder.as_ref() else {
        return false;
    };
    if known.reading || known.files.get(uri).is_some() {
        return false;
    }
    if known.at.is_none_or(|at| at.elapsed() > AGAIN) {
        begin(&mut folder);
        // What is new will be there once playing asks for it.
        return folder.as_ref().is_some_and(|folder| !folder.reading);
    }
    true
}

/// Opens the file that an address stands for. Blocking.
pub fn open(uri: &str) -> std::io::Result<std::fs::File> {
    platform::open_file(&place(uri)?).map_err(|e| e.kind().into())
}

/// As [`open`], but only what is the user's own and may go to other devices.
/// Downloads may be from Spotify, wherever the folder for local files is.
pub fn open_own(uri: &str, downloads: Option<&Path>) -> std::io::Result<std::fs::File> {
    let place = place(uri)?;
    if platform::is_download(downloads, &place) {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    platform::open_file(&place).map_err(|e| e.kind().into())
}

fn place(uri: &str) -> std::io::Result<String> {
    let reading = |folder: &mut Option<Folder>| folder.as_ref().is_some_and(|f| f.reading);
    let (folder, _) = READ
        .wait_timeout_while(folder(), PATIENCE, reading)
        .unwrap_or_else(PoisonError::into_inner);
    let files = folder.as_ref().map(|folder| folder.files.clone());
    drop(folder);
    let place = files.as_ref().and_then(|files| files.get(uri));
    place.cloned().ok_or(std::io::ErrorKind::NotFound.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::wav;

    #[test]
    fn finds_files_by_their_tags() {
        let dir = std::env::temp_dir().join(format!("local-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Sub")).unwrap();
        std::fs::write(dir.join("Sub/x.WAV"), wav("My Song", "Somebody", 1)).unwrap();
        std::fs::write(dir.join("No tags.wav"), wav("", "", 1)).unwrap();
        std::fs::write(dir.join("notes.txt"), "no music").unwrap();
        std::fs::write(dir.join("broken.mp3"), "no music").unwrap();
        let files = read(&dir);
        let place = files.get("spotify:local:Somebody::My+Song:1").unwrap();
        assert!(platform::open_file(place).is_ok() && place.ends_with("x.WAV"));
        assert!(files.get("spotify:local:::No+tags:1").is_some());
        assert!(files.get("spotify:local:::broken:0").is_none());

        set_folder(Some(&dir));
        assert!(open("spotify:local:Somebody::My+Song:1").is_ok());
        assert!(open("spotify:local:Somebody::Another:1").is_err());
        // Downloads stay here, also if they are among the local files.
        let own = |downloads: &Path| {
            let file = open_own("spotify:local:Somebody::My+Song:1", Some(downloads));
            file.map(drop).map_err(|e| e.kind())
        };
        let refused = Err(std::io::ErrorKind::PermissionDenied);
        assert_eq!(own(&dir), refused);
        assert_eq!(own(&dir.join("Sub/../Sub")), refused);
        assert_eq!(own(&dir.join("Other")), Ok(()));
        assert!(is_missing("spotify:local:Somebody::Another:1"));
        assert!(!is_missing("spotify:local:Somebody::My+Song:1"));
        assert!(!is_missing("spotify:track:1"));
        set_folder(None);
        assert!(is_missing("spotify:local:Somebody::My+Song:1"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
