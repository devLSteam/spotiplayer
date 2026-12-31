//! Finds devices in the local network. Asks for them a few times and only
//! listens for answers to that, so nothing runs without the user looking.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use super::{dlna, Target, Way};

const MDNS: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251)), 5353);
const SSDP: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(239, 255, 255, 250)), 1900);
/// More than that are not in one home.
const MOST: usize = 64;
const SERVICE: [&str; 4] = ["_googlecast", "_tcp", "local", ""];
const TICK: Duration = Duration::from_millis(200);
/// Such messages get lost easily, so it asks again: soon, and then rarely.
const SOON: Duration = Duration::from_secs(1);
const LATER: Duration = Duration::from_secs(8);

const A: u16 = 1;
const PTR: u16 = 12;
const TXT: u16 = 16;
const SRV: u16 = 33;

/// Reports devices as long as `wanted`, the same ones again and again. Blocks.
pub fn find(wanted: &(dyn Fn() -> bool + Sync), found: &(dyn Fn(Target) + Sync)) -> io::Result<()> {
    std::thread::scope(|scope| {
        let players = scope.spawn(move || find_players(SSDP, wanted, found));
        let cast = ask(MDNS, &question(), wanted, &|answer, from| {
            chromecasts(answer, from).into_iter().for_each(found);
        });
        let players = players.join().unwrap_or(Ok(()));
        cast.and(players)
    })
}

fn find_players(
    everybody: SocketAddr,
    wanted: &dyn Fn() -> bool,
    found: &dyn Fn(Target),
) -> io::Result<()> {
    let question = "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\n\
        MAN: \"ssdp:discover\"\r\nMX: 1\r\n\
        ST: urn:schemas-upnp-org:device:MediaRenderer:1\r\n\r\n";
    // They answer each question, but do not change that soon.
    let known = RefCell::new(HashMap::<String, Option<Target>>::new());
    ask(everybody, question.as_bytes(), wanted, &|answer, from| {
        let Some(location) = location(answer).filter(|_| is_near(from)) else {
            return;
        };
        let mut known = known.borrow_mut();
        if known.len() >= MOST && !known.contains_key(&location) {
            return;
        }
        let target = known
            .entry(location)
            .or_insert_with_key(|location| dlna::describe(location, from));
        target.iter().cloned().for_each(found);
    })
}

/// Where a player describes itself.
fn location(answer: &[u8]) -> Option<String> {
    let answer = std::str::from_utf8(answer).ok()?;
    let mut lines = answer.lines();
    lines
        .next()
        .filter(|first| first.starts_with("HTTP/1.1 200"))?;
    let mut fields = lines.filter_map(|line| line.split_once(':'));
    let (_, at) = fields.find(|(name, _)| name.eq_ignore_ascii_case("location"))?;
    Some(at.trim().to_string())
}

fn ask(
    everybody: SocketAddr,
    question: &[u8],
    wanted: &dyn Fn() -> bool,
    answered: &dyn Fn(&[u8], IpAddr),
) -> io::Result<()> {
    // Answers come right to this port and not to everybody.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_read_timeout(Some(TICK))?;
    let mut bytes = [0; 9000];
    let mut next = Instant::now();
    let mut asked = 0;
    while wanted() {
        if Instant::now() >= next {
            socket.send_to(question, everybody)?;
            asked += 1;
            next += if asked < 3 { SOON } else { LATER };
        }
        match socket.recv_from(&mut bytes) {
            Ok((length, from)) => answered(&bytes[..length], from.ip()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            // Windows tells that somebody did not want the question.
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn question() -> Vec<u8> {
    let mut out = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in SERVICE {
        out.push(label.len() as u8);
        out.extend(label.as_bytes());
    }
    // Answers are wanted here alone.
    out.extend([0, PTR as u8, 0x80, 1]);
    out
}

struct Record<'a> {
    name: String,
    kind: u16,
    /// Where its data is in the message.
    at: usize,
    data: &'a [u8],
}

fn number(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

/// A name in small letters, and where it ends.
fn name_at(message: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut name = String::new();
    let mut end = None;
    // Names may lead around in circles.
    for _ in 0..64 {
        let length = usize::from(*message.get(at)?);
        if length >= 0xc0 {
            end = end.or(Some(at + 2));
            at = usize::from(number(message, at)? & 0x3fff);
        } else if length == 0 {
            return Some((name, end.unwrap_or(at + 1)));
        } else {
            let label = message.get(at + 1..at + 1 + length)?;
            name += &String::from_utf8_lossy(label).to_lowercase();
            name.push('.');
            at += 1 + length;
        }
    }
    None
}

fn records(message: &[u8]) -> Option<Vec<Record<'_>>> {
    // Only answers.
    if message.get(2)? & 0x80 == 0 {
        return None;
    }
    let mut at = 12;
    for _ in 0..number(message, 4)? {
        at = name_at(message, at)?.1 + 4;
    }
    let count = (6..12).step_by(2).map(|at| number(message, at));
    let count: u32 = count.map(|count| u32::from(count.unwrap_or(0))).sum();
    let mut records = Vec::new();
    for _ in 0..count {
        let (name, end) = name_at(message, at)?;
        let kind = number(message, end)?;
        let gone = message.get(end + 4..end + 8)? == [0; 4];
        let length = usize::from(number(message, end + 8)?);
        let data = message.get(end + 10..end + 10 + length)?;
        at = end + 10 + length;
        if !gone {
            records.push(Record {
                name,
                kind,
                at: end + 10,
                data,
            });
        }
    }
    Some(records)
}

fn is_near(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local() || ip.is_loopback(),
        IpAddr::V6(_) => false,
    }
}

fn chromecasts(message: &[u8], from: IpAddr) -> Vec<Target> {
    let records = records(message).unwrap_or_default();
    let service = SERVICE.join(".");
    let of = |name: &str, kind| {
        let mut all = records.iter();
        all.find(|record| record.kind == kind && record.name == name)
    };
    let pointers = records
        .iter()
        .filter(|record| record.kind == PTR && record.name == service);
    let read = |pointer: &Record| {
        let (name, _) = name_at(message, pointer.at)?;
        let place = of(&name, SRV)?;
        let port = number(place.data, 4)?;
        let (host, _) = name_at(message, place.at + 6)?;
        let ip = of(&host, A).and_then(|a| <[u8; 4]>::try_from(a.data).ok());
        let ip = ip.map(IpAddr::from).filter(|ip| is_near(*ip));
        let ip = ip.or(Some(from).filter(|ip| is_near(*ip)))?;
        let mut about = of(&name, TXT)?.data;
        let (mut id, mut called, mut can) = (None, None, 0_u32);
        while let Some((length, rest)) = about.split_first() {
            let (text, rest) = rest.split_at_checked(usize::from(*length))?;
            about = rest;
            let text = String::from_utf8_lossy(text);
            match text.split_once('=') {
                Some(("id", value)) => id = Some(value.to_string()),
                Some(("fn", value)) => called = Some(value.to_string()),
                Some(("ca", value)) => can = value.parse().unwrap_or(0),
                _ => {}
            }
        }
        Some(Target {
            id: format!("cast:{}", id?),
            name: called.filter(|name| !name.trim().is_empty())?,
            // The first of its abilities is to show videos.
            screen: can & 1 == 1,
            way: Way::Chromecast((ip, port).into()),
        })
    };
    pointers.filter_map(read).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(out: &mut Vec<u8>, name: &[u8], kind: u16, data: &[u8]) {
        out.extend(name);
        out.extend(kind.to_be_bytes());
        out.extend([0, 1, 0, 0, 0, 120]);
        out.extend((data.len() as u16).to_be_bytes());
        out.extend(data);
    }

    fn answer() -> Vec<u8> {
        let mut out = question();
        out[2] = 0x84;
        out[7] = 1;
        out[11] = 3;
        // The service is at 12, the name of the device where it is told first.
        let device = out.len() as u8 + 12;
        record(&mut out, &[0xc0, 12], PTR, &[2, b'T', b'V', 0xc0, 12]);
        let mut text = Vec::new();
        for part in ["id=abc", "fn=Living Room", "ca=4101"] {
            text.push(part.len() as u8);
            text.extend(part.as_bytes());
        }
        record(&mut out, &[0xc0, device], TXT, &text);
        let place = [0, 0, 0, 0, 0x1f, 0x49, 1, b'h', 0];
        record(&mut out, &[0xc0, device], SRV, &place);
        record(&mut out, &[1, b'H', 0], A, &[192, 168, 1, 9]);
        out
    }

    #[test]
    fn reads_the_answer_of_a_device() {
        let from = IpAddr::from([192, 168, 1, 1]);
        let expected = Target {
            id: "cast:abc".into(),
            name: "Living Room".into(),
            screen: true,
            way: Way::Chromecast("192.168.1.9:8009".parse().unwrap()),
        };
        let mut answer = answer();
        assert_eq!(chromecasts(&answer, from), [expected]);
        // Nothing breaks it.
        for length in 0..answer.len() {
            assert!(chromecasts(&answer[..length], from).is_empty());
        }
        for at in 0..answer.len() {
            let old = std::mem::replace(&mut answer[at], 0xff);
            chromecasts(&answer, from);
            answer[at] = old;
        }
        assert!(chromecasts(&question(), from).is_empty());
    }

    #[test]
    fn finds_players() {
        let device = UdpSocket::bind("127.0.0.1:0").unwrap();
        let at = device.local_addr().unwrap();
        let (url, _) = crate::cast::tests::player();
        std::thread::spawn(move || {
            let mut bytes = [0; 512];
            let (length, from) = device.recv_from(&mut bytes).unwrap();
            assert!(bytes[..length].starts_with(b"M-SEARCH * HTTP/1.1\r\n"));
            let answer = format!("HTTP/1.1 200 OK\r\nLocation: {url}\r\n\r\n");
            device.send_to(answer.as_bytes(), from).unwrap();
        });
        let names = RefCell::new(Vec::new());
        find_players(at, &|| names.borrow().is_empty(), &|target| {
            names.borrow_mut().push(target.name);
        })
        .unwrap();
        assert_eq!(names.into_inner(), ["Hi-Fi & more"]);
    }

    #[test]
    fn asks_and_listens() {
        let device = UdpSocket::bind("127.0.0.1:0").unwrap();
        let at = device.local_addr().unwrap();
        let thread = std::thread::spawn(move || {
            let mut bytes = [0; 512];
            let (length, from) = device.recv_from(&mut bytes).unwrap();
            assert_eq!(bytes[..length], question());
            device.send_to(&answer(), from).unwrap();
        });
        let count = std::cell::Cell::new(0);
        ask(at, &question(), &|| count.get() == 0, &|answer, from| {
            count.set(chromecasts(answer, from).len());
        })
        .unwrap();
        thread.join().unwrap();
        assert_eq!(count.get(), 1);
    }
}
