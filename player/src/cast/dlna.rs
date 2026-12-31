//! Network players (DLNA or UPnP): plain HTTP with SOAP, which has to be asked
//! again and again for what they do.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use super::{Heard, Media, Remote, Target, Way};

const TRANSPORT: &str = "urn:schemas-upnp-org:service:AVTransport:1";
const RENDERING: &str = "urn:schemas-upnp-org:service:RenderingControl:1";
const PATIENCE: Duration = Duration::from_secs(5);
const LONGEST: u64 = 512 * 1024;
/// How often to ask what it does.
const GLANCE: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(100);
/// So many questions in a row without an answer, and it is gone.
const MISSES: u32 = 4;
/// How long it may stand still before it begins.
const BEGIN: Duration = Duration::from_secs(20);

/// Where a player takes orders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Renderer {
    address: SocketAddr,
    /// The paths of its services.
    transport: String,
    rendering: Option<String>,
}

/// Status and body of an answer.
fn http(
    address: SocketAddr,
    method: &str,
    path: &str,
    more: &str,
    body: &str,
) -> io::Result<(u16, String)> {
    let mut stream = TcpStream::connect_timeout(&address, PATIENCE)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    let length = body.len();
    // The old version, as answers in pieces are not worth it.
    let head = format!(
        "{method} {path} HTTP/1.0\r\nHost: {address}\r\n{more}Content-Length: {length}\r\n\
         Connection: close\r\n\r\n"
    );
    stream.write_all((head + body).as_bytes())?;
    let mut bytes = Vec::new();
    let mut end = None;
    let begun = Instant::now();
    let mut piece = [0; 4096];
    // Some do not hang up.
    while end.is_none_or(|end| bytes.len() < end) && (bytes.len() as u64) < LONGEST {
        if begun.elapsed() > PATIENCE {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let count = stream.read(&mut piece)?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&piece[..count]);
        if end.is_none() {
            end = end_of(&bytes);
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or(io::ErrorKind::InvalidData)?;
    let status = head.split(' ').nth(1).and_then(|code| code.parse().ok());
    Ok((status.ok_or(io::ErrorKind::InvalidData)?, body.to_string()))
}

/// Where the answer ends, if its head is there and tells.
fn end_of(bytes: &[u8]) -> Option<usize> {
    let head = bytes.windows(4).position(|end| end == b"\r\n\r\n")?;
    let text = String::from_utf8_lossy(&bytes[..head]);
    let mut lines = text.lines().filter_map(|line| line.split_once(':'));
    let (_, length) = lines.find(|(name, _)| name.eq_ignore_ascii_case("content-length"))?;
    Some(head + 4 + length.trim().parse::<usize>().ok()?)
}

/// The text of the first element with this name, whatever its namespace.
fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = xml;
    loop {
        rest = &rest[rest.find('<')? + 1..];
        let tag = &rest[..rest.find('>')?];
        let called = tag.split([' ', '\t', '\r', '\n', '/']).next()?;
        if called.rsplit(':').next() == Some(name) && !tag.starts_with('/') {
            if tag.ends_with('/') {
                return Some("");
            }
            let inside = &rest[tag.len() + 1..];
            return Some(inside[..inside.find(&format!("</{called}>"))?].trim());
        }
    }
}

fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '&' => out += "&amp;",
            '<' => out += "&lt;",
            '>' => out += "&gt;",
            '"' => out += "&quot;",
            '\'' => out += "&apos;",
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Address and path of a link, if it leads to this device.
fn place(url: &str, device: IpAddr) -> Option<(SocketAddr, String)> {
    let rest = url.strip_prefix("http://")?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let address = host.parse::<SocketAddr>().ok();
    let address = address.or_else(|| Some(SocketAddr::new(host.parse().ok()?, 80)))?;
    let sane = path.chars().all(|c| c.is_ascii_graphic());
    (address.ip() == device && sane).then(|| (address, format!("/{path}")))
}

/// Reads what a device says about itself at the address it told. Blocks.
pub(super) fn describe(location: &str, device: IpAddr) -> Option<Target> {
    let (address, path) = place(location, device)?;
    let (status, xml) = http(address, "GET", &path, "", "").ok()?;
    if status != 200 {
        return None;
    }
    let base = element(&xml, "URLBase").and_then(|base| place(base, device));
    let base = base.map_or(address, |(address, _)| address);
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    let control = |kind: &str| {
        let mut services = xml.split("<service>").skip(1);
        // Newer versions can do the same.
        let service = services.find(|service| {
            element(service, "serviceType").is_some_and(|found| found.contains(kind))
        })?;
        let url = unescape(element(service, "controlURL")?);
        let (at, path) = if url.starts_with("http://") {
            place(&url, device)?
        } else if url.starts_with('/') {
            (base, url)
        } else {
            (base, format!("{folder}/{url}"))
        };
        let sane = path.chars().all(|c| c.is_ascii_graphic());
        (sane && at == base).then_some(path)
    };
    let name = unescape(element(&xml, "friendlyName")?);
    Some(Target {
        id: format!("dlna:{}", element(&xml, "UDN")?),
        name: Some(name).filter(|name| !name.is_empty())?,
        screen: false,
        way: Way::Dlna(Renderer {
            address: base,
            transport: control(":AVTransport:")?,
            rendering: control(":RenderingControl:"),
        }),
    })
}

/// Like 0:03:25.
fn clock(ms: u32) -> String {
    let seconds = ms / 1000;
    format!(
        "{}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn read_clock(text: &str) -> Option<u32> {
    let whole = text.split('.').next()?;
    let mut parts = whole.split(':');
    let mut next = || parts.next()?.parse::<u32>().ok();
    let (hours, minutes, seconds) = (next()?, next()?, next()?);
    let minutes = hours.checked_mul(60)?.checked_add(minutes)?;
    minutes
        .checked_mul(60)?
        .checked_add(seconds)?
        .checked_mul(1000)
}

/// What the player shows, in the form it expects.
fn about(media: &Media) -> String {
    let cover = media.cover.as_ref().map_or_else(String::new, |url| {
        format!("<upnp:albumArtURI>{}</upnp:albumArtURI>", escape(url))
    });
    let length = match media.duration_ms {
        0 => String::new(),
        ms => format!(" duration=\"{}\"", clock(ms)),
    };
    let artist = escape(&media.artist);
    format!(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\">\
         <item id=\"0\" parentID=\"-1\" restricted=\"1\"><dc:title>{}</dc:title>\
         <dc:creator>{artist}</dc:creator><upnp:artist>{artist}</upnp:artist>{cover}\
         <upnp:class>object.item.audioItem.musicTrack</upnp:class>\
         <res protocolInfo=\"http-get:*:{}:*\"{length}>{}</res></item></DIDL-Lite>",
        escape(&media.title),
        media.kind,
        escape(&media.url),
    )
}

pub(super) struct Dlna {
    at: Renderer,
    here: IpAddr,
    /// The address of the song, or nothing.
    url: String,
    /// When it was loaded, until it begins.
    loaded: Option<Instant>,
    asked: Instant,
    misses: u32,
    volume: Option<u32>,
}

impl Dlna {
    pub fn connect(renderer: &Renderer) -> io::Result<Self> {
        let stream = TcpStream::connect_timeout(&renderer.address, PATIENCE)?;
        Ok(Self {
            at: renderer.clone(),
            here: stream.local_addr()?.ip(),
            url: String::new(),
            loaded: None,
            asked: Instant::now(),
            misses: 0,
            volume: None,
        })
    }

    /// `Ok(None)` if the device does not want to.
    fn call(&self, service: &str, action: &str, inside: &str) -> io::Result<Option<String>> {
        let path = match (service, &self.at.rendering) {
            (RENDERING, Some(path)) => path,
            (RENDERING, None) => return Ok(None),
            _ => &self.at.transport,
        };
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
             <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
             s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body>\
             <u:{action} xmlns:u=\"{service}\"><InstanceID>0</InstanceID>{inside}</u:{action}>\
             </s:Body></s:Envelope>"
        );
        let more = format!(
            "Content-Type: text/xml; charset=\"utf-8\"\r\nSOAPAction: \"{service}#{action}\"\r\n"
        );
        let (status, answer) = http(self.at.address, "POST", path, &more, &body)?;
        if status != 200 {
            log::info!("the player refuses {action}: {status}");
        }
        Ok((status == 200).then_some(answer))
    }

    fn transport(&self, action: &str, inside: &str) -> io::Result<Option<String>> {
        self.call(TRANSPORT, action, inside)
    }

    fn look(&mut self) -> io::Result<Vec<Heard>> {
        let mut heard = Vec::new();
        let answer = self.call(RENDERING, "GetVolume", "<Channel>Master</Channel>")?;
        let volume = answer.and_then(|xml| element(&xml, "CurrentVolume")?.parse::<u32>().ok());
        if volume.is_some() && volume != self.volume {
            self.volume = volume;
            heard.extend(volume.map(|volume| Heard::Volume(volume.min(100) as f32 / 100.0)));
        }
        if self.url.is_empty() {
            return Ok(heard);
        }
        let state = self.transport("GetTransportInfo", "")?.unwrap_or_default();
        let state = element(&state, "CurrentTransportState").unwrap_or_default();
        let place = self.transport("GetPositionInfo", "")?.unwrap_or_default();
        let url = element(&place, "TrackURI")
            .map(unescape)
            .unwrap_or_default();
        let ours = url.is_empty() || url == self.url;
        if matches!(state, "PLAYING" | "PAUSED_PLAYBACK") {
            if !ours {
                // Right after loading, it may still tell about the one before.
                if self.loaded.is_none_or(|at| at.elapsed() > BEGIN) {
                    heard.push(Heard::Gone);
                }
                return Ok(heard);
            }
            self.loaded = None;
            let position = element(&place, "RelTime").and_then(read_clock);
            heard.push(Heard::State {
                playing: state == "PLAYING",
                position_ms: position.unwrap_or(0),
            });
        } else if matches!(state, "STOPPED" | "NO_MEDIA_PRESENT") {
            match self.loaded {
                Some(at) if at.elapsed() < BEGIN => {}
                Some(_) => heard.push(Heard::Failed),
                None => heard.push(Heard::Ended),
            }
            if self.loaded.is_none_or(|at| at.elapsed() >= BEGIN) {
                self.url.clear();
            }
        }
        Ok(heard)
    }
}

impl Remote for Dlna {
    fn here(&self) -> IpAddr {
        self.here
    }

    fn load(&mut self, media: &Media, _position_ms: u32, _play: bool) -> io::Result<()> {
        self.url.clone_from(&media.url);
        self.loaded = Some(Instant::now());
        self.asked = Instant::now();
        let inside = format!(
            "<CurrentURI>{}</CurrentURI><CurrentURIMetaData>{}</CurrentURIMetaData>",
            escape(&media.url),
            escape(&about(media))
        );
        if self.transport("SetAVTransportURI", &inside)?.is_none() {
            // It tells so with the next question.
            self.loaded = Instant::now().checked_sub(BEGIN);
            return Ok(());
        }
        self.play()
    }

    fn play(&mut self) -> io::Result<()> {
        self.transport("Play", "<Speed>1</Speed>").map(drop)
    }

    fn pause(&mut self) -> io::Result<()> {
        self.transport("Pause", "").map(drop)
    }

    fn seek(&mut self, position_ms: u32) -> io::Result<()> {
        let to = clock(position_ms);
        let inside = format!("<Unit>REL_TIME</Unit><Target>{to}</Target>");
        self.transport("Seek", &inside).map(drop)
    }

    fn stop(&mut self) -> io::Result<()> {
        self.url.clear();
        self.transport("Stop", "").map(drop)
    }

    fn set_volume(&mut self, volume: f32) -> io::Result<()> {
        let volume = (volume * 100.0).round() as u32;
        self.volume = Some(volume);
        let inside = format!("<Channel>Master</Channel><DesiredVolume>{volume}</DesiredVolume>");
        self.call(RENDERING, "SetVolume", &inside).map(drop)
    }

    fn listen(&mut self) -> io::Result<Vec<Heard>> {
        if self.asked.elapsed() < GLANCE {
            std::thread::sleep(TICK);
            return Ok(Vec::new());
        }
        let heard = self.look();
        self.asked = Instant::now();
        match heard {
            Ok(heard) => {
                self.misses = 0;
                Ok(heard)
            }
            Err(_) if self.misses < MISSES => {
                self.misses += 1;
                Ok(Vec::new())
            }
            Err(e) => Err(e),
        }
    }

    fn leave(&mut self) {
        if !self.url.is_empty() {
            let _ = self.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_it_is_told() {
        let xml = "<?xml?><a:b x=\"1\"><RelTime>0:01:05.5</RelTime><Empty/></a:b>";
        assert_eq!(element(xml, "RelTime").and_then(read_clock), Some(65_000));
        assert_eq!(element(xml, "Empty"), Some(""));
        assert_eq!(element(xml, "None"), None);
        assert_eq!(element("<b", "b"), None);
        assert_eq!(read_clock("NOT_IMPLEMENTED"), None);
        assert_eq!(read_clock("4294967295:0:0"), None);
        assert_eq!(clock(3_725_900), "1:02:05");
        assert_eq!(unescape(&escape("<A & \"B\">")), "<A & \"B\">");
    }

    #[test]
    fn links_only_lead_to_the_device() {
        let device = IpAddr::from([192, 168, 1, 5]);
        let at = |url| place(url, device);
        assert_eq!(at("http://192.168.1.5:80/a?b").unwrap().1, "/a?b");
        assert!(at("http://192.168.1.6/a").is_none());
        assert!(at("http://example.org/a").is_none());
        assert!(at("https://192.168.1.5/a").is_none());
        assert!(at("http://192.168.1.5/a\r\nX: y").is_none());
    }
}
