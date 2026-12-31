//! Hands the current and the next song to the device that plays. Only what an
//! [`Offer`] was made for can be loaded, under an address nobody can guess.

use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use spotiplayer_core::casting;

use super::Lend;
use crate::files::Wanted;
use crate::machine::Item;

/// Devices ask with a few connections at once.
const MOST: usize = 12;
const LONGEST_HEAD: usize = 8 * 1024;
const PATIENCE: Duration = Duration::from_secs(10);
/// A device that is paused takes nothing for a while.
const PAUSE: Duration = Duration::from_secs(10 * 60);

/// A song that may be handed out. There is no other way to get one than
/// [`Offer::new`], and [`Server`] takes nothing else.
#[derive(Debug)]
pub(super) struct Offer {
    file: File,
    size: u64,
    pub kind: &'static str,
}

impl Offer {
    /// Fails with [`io::ErrorKind::PermissionDenied`] for all music from
    /// Spotify, streamed or downloaded.
    pub fn new(item: &Item, lend: &Lend, wanted: Wanted) -> io::Result<Self> {
        if casting::origin(&item.uri).is_none() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // Not `item.file`, which may be a download.
        let file = lend(&item.uri, wanted)?;
        let about = file.metadata()?;
        let mut head = [0; 12];
        let length = read_at(&file, &mut head, 0)?;
        let kind = kind_of(&head[..length]).filter(|_| about.is_file());
        Ok(Self {
            file,
            size: about.len(),
            kind: kind.ok_or(io::ErrorKind::InvalidData)?,
        })
    }
}

/// The type of the sound, by how the file begins.
fn kind_of(head: &[u8]) -> Option<&'static str> {
    Some(match head {
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'A', b'V', b'E', ..] => "audio/wav",
        [b'f', b'L', b'a', b'C', ..] => "audio/flac",
        [b'O', b'g', b'g', b'S', ..] => "audio/ogg",
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => "audio/mp4",
        [b'I', b'D', b'3', ..] => "audio/mpeg",
        [0xff, second, ..] if second & 0xe0 == 0xe0 => "audio/mpeg",
        _ => return None,
    })
}

/// Several connections read the same file, so its own place is of no use.
#[cfg(unix)]
fn read_at(file: &File, bytes: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, bytes, at)
}

#[cfg(windows)]
fn read_at(file: &File, bytes: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, bytes, at)
}

#[derive(Default)]
struct Shared {
    /// By the path of their address.
    offers: Mutex<Vec<(String, Arc<Offer>)>>,
    ended: AtomicBool,
    open: AtomicUsize,
}

impl Shared {
    fn offers(&self) -> MutexGuard<'_, Vec<(String, Arc<Offer>)>> {
        self.offers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self, path: &str) -> Option<Arc<Offer>> {
        let offers = self.offers();
        let found = offers.iter().find(|(known, _)| known == path);
        found.map(|(_, offer)| offer.clone())
    }
}

/// Runs until it is dropped.
pub(super) struct Server {
    address: SocketAddr,
    shared: Arc<Shared>,
}

impl Server {
    /// Only reachable at this address of the device.
    pub fn start(here: IpAddr) -> io::Result<Self> {
        let listener = TcpListener::bind((here, 0))?;
        let address = listener.local_addr()?;
        let shared = Arc::new(Shared::default());
        let server = Self {
            address,
            shared: shared.clone(),
        };
        std::thread::Builder::new()
            .name("cast server".into())
            .spawn(move || run(&listener, &shared))?;
        Ok(server)
    }

    /// Returns the address of the song.
    pub fn offer(&self, offer: Offer) -> String {
        let path = format!("/{:032x}", rand::random::<u128>());
        let url = format!("http://{}{path}", self.address);
        self.shared.offers().push((path, Arc::new(offer)));
        url
    }

    /// All others cannot be loaded any more.
    pub fn only(&self, song: Option<&str>, next: Option<&str>) {
        let is = |url: Option<&str>, path: &str| url.is_some_and(|url| url.ends_with(path));
        self.shared
            .offers()
            .retain(|(path, _)| is(song, path) || is(next, path));
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.ended.store(true, Ordering::Relaxed);
        self.shared.offers().clear();
        // Wakes it up.
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
    }
}

fn run(listener: &TcpListener, shared: &Arc<Shared>) {
    let mut streams: Vec<(TcpStream, Arc<AtomicBool>)> = Vec::new();
    for stream in listener.incoming() {
        if shared.ended.load(Ordering::Relaxed) {
            break;
        }
        streams.retain(|(_, done)| !done.load(Ordering::Relaxed));
        let Ok(stream) = stream else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        if shared.open.load(Ordering::Relaxed) >= MOST {
            continue;
        }
        let Ok(copy) = stream.try_clone() else {
            continue;
        };
        let done = Arc::new(AtomicBool::new(false));
        streams.push((copy, done.clone()));
        shared.open.fetch_add(1, Ordering::Relaxed);
        let shared = shared.clone();
        std::thread::spawn(move || {
            // It often hangs up in the middle, which is fine.
            let _ = answer(&stream, &shared);
            // There is a copy that would keep it open.
            let _ = stream.shutdown(Shutdown::Both);
            shared.open.fetch_sub(1, Ordering::Relaxed);
            done.store(true, Ordering::Relaxed);
        });
    }
    for (stream, _) in streams {
        let _ = stream.shutdown(Shutdown::Both);
    }
}

fn read_head(mut stream: &TcpStream) -> io::Result<String> {
    let mut head = Vec::new();
    let mut bytes = [0; 1024];
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        let length = stream.read(&mut bytes)?;
        if length == 0 || head.len() + length > LONGEST_HEAD {
            return Err(io::ErrorKind::InvalidData.into());
        }
        head.extend_from_slice(&bytes[..length]);
    }
    String::from_utf8(head).map_err(|_| io::ErrorKind::InvalidData.into())
}

/// The first byte and the one after the last. `Err` if there is nothing.
fn range_of(range: &str, size: u64) -> Option<Result<(u64, u64), ()>> {
    // Several at once may be answered with everything.
    let (from, to) = range.trim().strip_prefix("bytes=")?.split_once('-')?;
    let (start, end) = match (from.trim(), to.trim()) {
        ("", last) => (size.saturating_sub(last.parse().ok()?), size),
        (from, "") => (from.parse().ok()?, size),
        (from, to) => {
            let (from, to) = (from.parse::<u64>().ok()?, to.parse::<u64>().ok()?);
            if to < from {
                return None;
            }
            (from, to.saturating_add(1).min(size))
        }
    };
    Some(match start < end {
        true => Ok((start, end)),
        false => Err(()),
    })
}

fn answer(mut stream: &TcpStream, shared: &Shared) -> io::Result<()> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PAUSE))?;
    let head = read_head(stream)?;
    let mut lines = head.split("\r\n");
    let mut words = lines.next().unwrap_or_default().split(' ');
    let (method, path) = (
        words.next().unwrap_or_default(),
        words.next().unwrap_or_default(),
    );
    let mut refuse = |status: &str, more: &str| {
        let answer =
            format!("HTTP/1.1 {status}\r\n{more}Content-Length: 0\r\nConnection: close\r\n\r\n");
        stream.write_all(answer.as_bytes())
    };
    if !matches!(method, "GET" | "HEAD") {
        return refuse("405 Method Not Allowed", "Allow: GET, HEAD\r\n");
    }
    let Some(offer) = shared.get(path) else {
        return refuse("404 Not Found", "");
    };
    let range = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("range"))
        .and_then(|(_, range)| range_of(range, offer.size));
    let size = offer.size;
    let (status, start, end) = match range {
        None => ("200 OK", 0, size),
        Some(Ok((start, end))) => ("206 Partial Content", start, end),
        Some(Err(())) => {
            let more = format!("Content-Range: bytes */{size}\r\n");
            return refuse("416 Range Not Satisfiable", &more);
        }
    };
    let mut answer = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\n\
         Access-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nConnection: close\r\n",
        offer.kind,
        end - start
    );
    if range.is_some() {
        answer += &format!("Content-Range: bytes {start}-{}/{size}\r\n", end - 1);
    }
    answer += "\r\n";
    stream.write_all(answer.as_bytes())?;
    if method == "HEAD" {
        return Ok(());
    }
    let mut bytes = vec![0; 64 * 1024];
    let mut at = start;
    // Also ends once the song is not offered any more.
    while at < end && shared.get(path).is_some() {
        let most = bytes.len().min((end - at).try_into().unwrap_or(usize::MAX));
        let length = read_at(&offer.file, &mut bytes[..most], at)?;
        if length == 0 {
            break;
        }
        stream.write_all(&bytes[..length])?;
        at += length as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ranges() {
        assert_eq!(range_of("bytes=0-", 10), Some(Ok((0, 10))));
        assert_eq!(range_of(" bytes=2-3", 10), Some(Ok((2, 4))));
        assert_eq!(range_of("bytes=2-99", 10), Some(Ok((2, 10))));
        assert_eq!(range_of("bytes=-4", 10), Some(Ok((6, 10))));
        assert_eq!(range_of("bytes=10-", 10), Some(Err(())));
        assert_eq!(range_of("bytes=-0", 10), Some(Err(())));
        assert_eq!(range_of("bytes=5-2", 10), None);
        assert_eq!(range_of("bytes=0-1,4-5", 10), None);
        assert_eq!(range_of("pages=1-2", 10), None);
    }

    #[test]
    fn knows_sounds_by_their_head() {
        assert_eq!(kind_of(b"\0\0\0\x18ftypdash"), Some("audio/mp4"));
        assert_eq!(kind_of(b"RIFF1234WAVE"), Some("audio/wav"));
        assert_eq!(kind_of(b"ID3\x04"), Some("audio/mpeg"));
        assert_eq!(kind_of(b"\xff\xfb\x90\0"), Some("audio/mpeg"));
        assert_eq!(kind_of(b"root:x:0:0:r"), None);
        assert_eq!(kind_of(b""), None);
    }
}
