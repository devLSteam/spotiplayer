//! Lets the app run only once: a second start hands its links to the first and
//! ends. Whoever holds the lock is the first; the system frees it with the
//! process.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

/// The first may have to show its window before it can answer.
const PATIENCE: Duration = Duration::from_secs(10);
const LONGEST: u64 = 64 * 1024;

static LOCK: OnceLock<File> = OnceLock::new();

/// Whether this is the first. Otherwise the first has taken the links.
pub fn is_first(folder: &Path, links: &str) -> bool {
    let begun = Instant::now();
    while begun.elapsed() < PATIENCE {
        match lock(folder) {
            Ok(Some(lock)) => {
                let _ = LOCK.set(lock);
                return true;
            }
            Ok(None) => {}
            Err(e) => {
                log::warn!("cannot see whether the app runs already: {e}");
                return true;
            }
        }
        // It may just be starting, or ending.
        match hand_over(folder, links) {
            Ok(()) => return false,
            Err(e) => log::debug!("no answer yet: {e}"),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    log::warn!("the app that runs already does not answer");
    true
}

/// `None` if somebody else has it.
fn lock(folder: &Path) -> io::Result<Option<File>> {
    std::fs::create_dir_all(folder)?;
    let path = folder.join(format!("{}.lock", super::APP_ID));
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// One line there, and one byte back once it was taken.
fn hand_over(folder: &Path, links: &str) -> io::Result<()> {
    let mut stream = system::connect(folder)?;
    let line = format!("{}\n", links.replace(['\r', '\n'], " "));
    let (done, answer) = mpsc::channel();
    // Pipes of Windows cannot stop waiting by themselves.
    std::thread::spawn(move || {
        let answer = stream
            .write_all(line.as_bytes())
            .and_then(|()| stream.read_exact(&mut [0]));
        let _ = done.send(answer);
    });
    let answer = answer.recv_timeout(PATIENCE);
    answer.map_err(io::Error::other)?
}

/// Runs `taken` with what later starts bring along, on a thread. It returns
/// whether that arrived.
pub fn listen(folder: &Path, taken: impl Fn(String) -> bool + Send + 'static) {
    if LOCK.get().is_some() {
        serve(folder, taken);
    }
}

fn serve(folder: &Path, taken: impl Fn(String) -> bool + Send + 'static) {
    let folder = folder.to_path_buf();
    std::thread::spawn(move || {
        let ended = system::serve(&folder, |mut stream| {
            let mut line = String::new();
            BufReader::new((&mut stream).take(LONGEST)).read_line(&mut line)?;
            if line.ends_with('\n') && taken(line.trim().to_string()) {
                stream.write_all(&[1])?;
            }
            Ok(())
        });
        if let Err(e) = ended {
            log::warn!("links do not reach this app: {e}");
        }
    });
}

#[cfg(unix)]
mod system {
    use std::os::unix::net::{UnixListener, UnixStream};

    use super::*;

    fn socket(folder: &Path) -> std::path::PathBuf {
        folder.join(format!("{}.socket", super::super::APP_ID))
    }

    pub fn connect(folder: &Path) -> io::Result<UnixStream> {
        UnixStream::connect(socket(folder))
    }

    pub fn serve(folder: &Path, answer: impl Fn(UnixStream) -> io::Result<()>) -> io::Result<()> {
        let path = socket(folder);
        // Left by an earlier run, as this one has the lock.
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        loop {
            let (stream, _) = listener.accept()?;
            stream.set_read_timeout(Some(PATIENCE))?;
            if let Err(e) = answer(stream) {
                log::debug!("a start that says nothing: {e}");
            }
        }
    }
}

#[cfg(windows)]
mod system {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    use windows::core::HSTRING;
    use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, HANDLE};
    use windows::Win32::Storage::FileSystem::{FlushFileBuffers, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

    use super::*;

    /// All users share the names of pipes, but not the folder.
    fn name(folder: &Path) -> String {
        let folder = folder.display().to_string();
        let folder = folder.replace(|c: char| !c.is_alphanumeric(), "-");
        format!(r"\\.\pipe\{}-{folder}", super::super::APP_ID)
    }

    pub fn connect(folder: &Path) -> io::Result<File> {
        let pipe = File::options().read(true).write(true).open(name(folder))?;
        // Only who was started last may bring a window to the front.
        // SAFETY: takes a number.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        Ok(pipe)
    }

    pub fn serve(folder: &Path, answer: impl Fn(&File) -> io::Result<()>) -> io::Result<()> {
        let name = HSTRING::from(name(folder));
        loop {
            // SAFETY: the name lives longer than the call, and the handle
            // belongs to nobody else.
            let pipe = unsafe {
                let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT;
                let mode = mode | PIPE_REJECT_REMOTE_CLIENTS;
                let most = PIPE_UNLIMITED_INSTANCES;
                let pipe =
                    CreateNamedPipeW(&name, PIPE_ACCESS_DUPLEX, mode, most, 4096, 4096, 0, None);
                if pipe.is_invalid() {
                    return Err(io::Error::last_os_error());
                }
                File::from_raw_handle(pipe.0)
            };
            let handle = HANDLE(pipe.as_raw_handle());
            // SAFETY: the handle is open.
            if let Err(e) = unsafe { ConnectNamedPipe(handle, None) } {
                if e.code() != ERROR_PIPE_CONNECTED.to_hresult() {
                    return Err(e.into());
                }
            }
            if let Err(e) = answer(&pipe) {
                log::debug!("a start that says nothing: {e}");
            }
            // Closing drops what was not read yet.
            // SAFETY: the handle is open.
            let _ = unsafe { FlushFileBuffers(handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hands_links_to_the_first() {
        let name = format!("spotidownloader-instance-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        let first = lock(&folder).unwrap();
        assert!(first.is_some());
        assert!(lock(&folder).unwrap().is_none());
        assert!(hand_over(&folder, "spotify:track:1").is_err());

        let (send, received) = mpsc::channel();
        serve(&folder, move |text| {
            let known = !text.is_empty();
            send.send(text).unwrap();
            known
        });
        // Waits until it listens.
        assert!(!is_first(&folder, "spotify:track:1\nspotify:album:2"));
        let text = received.recv().unwrap();
        assert_eq!(text, "spotify:track:1 spotify:album:2");
        // It was not taken.
        assert!(hand_over(&folder, "").is_err());
        drop(first);
        assert!(lock(&folder).unwrap().is_some());
        let _ = std::fs::remove_dir_all(&folder);
    }
}
