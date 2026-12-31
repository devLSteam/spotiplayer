use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;

use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::{json, Value};

use super::chromecast::Message;
use super::*;
use crate::{Command, Context, Engine, Event, Hooks, Media, Snapshot, Status, Streaming};

const SONG_MS: u32 = 4000;

/// What the pretended device was asked to do, and what it loaded.
#[derive(Default)]
struct Seen {
    loads: Vec<Value>,
    bodies: Vec<Vec<u8>>,
    orders: Vec<String>,
    /// To be done by the device on its own.
    acts: Vec<&'static str>,
    ended: bool,
}

type Shared = Arc<Mutex<Seen>>;

fn fetch(url: &str, range: &str) -> (String, Vec<u8>) {
    let (host, path) = url
        .strip_prefix("http://")
        .unwrap()
        .split_once('/')
        .unwrap();
    let mut stream = TcpStream::connect(host).unwrap();
    write!(stream, "GET /{path} HTTP/1.1\r\nHost: x\r\n{range}\r\n").unwrap();
    let mut all = Vec::new();
    stream.read_to_end(&mut all).unwrap();
    let end = all.windows(4).position(|end| end == b"\r\n\r\n").unwrap() + 4;
    let body = all.split_off(end);
    (String::from_utf8(all).unwrap(), body)
}

/// Behaves like a Chromecast, on this computer.
fn device(seen: Shared) -> Target {
    let made = rcgen::generate_simple_self_signed(vec!["device".into()]).unwrap();
    let key = rustls::pki_types::PrivateKeyDer::try_from(made.signing_key.serialize_der()).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![made.cert.der().clone()], key)
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (tcp, _) = listener.accept().unwrap();
        tcp.set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let tls = ServerConnection::new(Arc::new(config)).unwrap();
        serve(StreamOwned::new(tls, tcp), &seen);
        seen.lock().unwrap().ended = true;
    });
    Target {
        id: "cast:test".into(),
        name: "Test".into(),
        screen: true,
        way: Way::Chromecast(address),
    }
}

fn serve(mut stream: StreamOwned<ServerConnection, TcpStream>, seen: &Shared) {
    let mut received = Vec::new();
    let mut song = 0;
    let mut url = String::new();
    let mut state = "IDLE";
    let mut position = 0.0;
    let mut since = Instant::now();
    loop {
        let mut say = |namespace: &str, payload: Value| {
            let message = Message {
                source: if namespace == "receiver" {
                    "receiver-0"
                } else {
                    "app-1"
                }
                .into(),
                destination: "sender-0".into(),
                namespace: match namespace {
                    "media" => "urn:x-cast:com.google.cast.media".into(),
                    other => format!("urn:x-cast:com.google.cast.{other}"),
                },
                payload: payload.to_string(),
            };
            let _ = stream.write_all(&message.encode());
        };
        let now = |state: &str, position: f64, since: Instant| match state {
            "PLAYING" => position + since.elapsed().as_secs_f64(),
            _ => position,
        };
        let status = |state: &str, at: f64, song: i64, url: &str, reason: Option<&str>| {
            json!({ "type": "MEDIA_STATUS", "requestId": 0, "status": [{
                "mediaSessionId": song, "playerState": state, "currentTime": at,
                "idleReason": reason, "media": { "contentId": url },
            }] })
        };
        let act = seen.lock().unwrap().acts.pop();
        match act {
            Some("pause") => {
                position = now(state, position, since);
                state = "PAUSED";
                say("media", status(state, position, song, &url, None));
            }
            Some("vanish") => return,
            _ => {}
        }
        if state == "PLAYING" && now(state, position, since) * 1000.0 > f64::from(SONG_MS) {
            state = "IDLE";
            say("media", status(state, 0.0, song, &url, Some("FINISHED")));
        }
        let mut bytes = [0; 4096];
        match stream.read(&mut bytes) {
            Ok(0) => return,
            Ok(length) => received.extend_from_slice(&bytes[..length]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
        while let Some(message) = Message::take(&mut received).unwrap() {
            let payload: Value = serde_json::from_str(&message.payload).unwrap();
            let kind = payload["type"].as_str().unwrap();
            let mut say = |namespace: &str, payload: Value| {
                let message = Message {
                    source: if namespace == "receiver" {
                        "receiver-0"
                    } else {
                        "app-1"
                    }
                    .into(),
                    destination: "sender-0".into(),
                    namespace: format!("urn:x-cast:com.google.cast.{namespace}"),
                    payload: payload.to_string(),
                };
                let _ = stream.write_all(&message.encode());
            };
            if !matches!(kind, "PING" | "PONG" | "GET_STATUS" | "CONNECT") {
                seen.lock().unwrap().orders.push(kind.into());
            }
            let at = now(state, position, since);
            match kind {
                "PING" => say("tp.heartbeat", json!({ "type": "PONG" })),
                "LAUNCH" => say(
                    "receiver",
                    json!({ "type": "RECEIVER_STATUS", "status": {
                        "volume": { "level": 0.5 },
                        "applications": [{ "appId": payload["appId"], "sessionId": "s", "transportId": "app-1" }],
                    } }),
                ),
                "LOAD" => {
                    url = payload["media"]["contentId"].as_str().unwrap().into();
                    let (head, body) = fetch(&url, "");
                    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
                    let mut seen = seen.lock().unwrap();
                    seen.loads.push(payload.clone());
                    seen.bodies.push(body);
                    song += 1;
                    state = "PLAYING";
                    position = payload["currentTime"].as_f64().unwrap();
                    since = Instant::now();
                    say("media", status(state, position, song, &url, None));
                }
                "PAUSE" | "PLAY" | "SEEK" => {
                    assert_eq!(payload["mediaSessionId"], song);
                    position = payload["currentTime"].as_f64().unwrap_or(at);
                    since = Instant::now();
                    state = match kind {
                        "PAUSE" => "PAUSED",
                        "PLAY" => "PLAYING",
                        _ => state,
                    };
                    say("media", status(state, position, song, &url, None));
                }
                "GET_STATUS" => say("media", status(state, at, song, &url, None)),
                _ => {}
            }
        }
    }
}

fn song(uri: &str) -> Item {
    Item {
        uri: uri.into(),
        title: uri.into(),
        artist: "Somebody".into(),
        cover_url: Some("https://example.org/cover.jpg".into()),
        duration_ms: SONG_MS,
        // A download, which must not be used.
        file: Some("from spotify".into()),
        ..Default::default()
    }
}

const YOUTUBE: &str = "spotify:yt-track:dQw4w9WgXcQ";
const OWN: &str = "spotify:local:A:B:C:4";
const SPOTIFY: &str = "spotify:track:4uLU6hMCjMI75M1A2tKUQC";
/// A file of the user that is a download from Spotify.
const COPIED: &str = "spotify:local:A:B:Copied:4";

#[derive(Clone, Default)]
struct Shown {
    now: Arc<Mutex<Snapshot>>,
    cast: Arc<Mutex<Vec<bool>>>,
    errors: Arc<Mutex<Vec<String>>>,
    lent: Arc<Mutex<Vec<String>>>,
}

fn sound(uri: &str) -> Vec<u8> {
    let mut sound = b"RIFF\0\0\0\0WAVE".to_vec();
    sound.extend(uri.as_bytes());
    sound
}

fn lend(lent: Arc<Mutex<Vec<String>>>) -> Lend {
    Arc::new(move |uri, _| {
        lent.lock().unwrap().push(uri.into());
        if uri == COPIED {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut file = tempfile::tempfile()?;
        file.write_all(&sound(uri))?;
        Ok(file)
    })
}

fn play(items: &[&str]) -> (Engine, Shown) {
    let shown = Shown::default();
    let hooks = Hooks {
        connect: Box::new(|| Box::pin(async { Err("offline".into()) })),
        open: Arc::new(|_, _| {
            Ok(Media::Tone {
                seed: 1,
                duration_ms: 60_000,
            })
        }),
        lend: lend(shown.lent.clone()),
        streaming: Box::new(|| Streaming {
            kbps: 320,
            normalise: false,
        }),
        event: Box::new({
            let shown = shown.clone();
            move |event| match event {
                Event::Changed(now) => *shown.now.lock().unwrap() = *now,
                Event::Cast(target) => shown.cast.lock().unwrap().push(target.is_some()),
                Event::Error(e) => shown.errors.lock().unwrap().push(e),
                _ => {}
            }
        }),
    };
    let engine = Engine::start(&tokio::runtime::Handle::current(), hooks);
    engine.send(Command::Restore {
        context: Context::default(),
        items: items.iter().map(|uri| song(uri)).collect(),
        start: 0,
        position_ms: 1000,
    });
    (engine, shown)
}

async fn until(what: &str, is: impl Fn() -> bool) {
    let begun = Instant::now();
    while !is() {
        assert!(begun.elapsed() < Duration::from_secs(20), "never: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

impl Shown {
    fn is(&self, uri: &str, status: Status) -> bool {
        let now = self.now.lock().unwrap();
        now.status == status && now.item.as_ref().is_some_and(|item| item.uri == uri)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn plays_a_queue_on_a_chromecast() {
    let seen = Shared::default();
    let (engine, shown) = play(&[YOUTUBE, SPOTIFY, SPOTIFY, OWN]);
    engine.cast(Some(device(seen.clone())));
    until("connects", || *shown.cast.lock().unwrap() == [true]).await;
    // Nothing plays before the user wants it.
    assert!(seen.lock().unwrap().loads.is_empty());
    engine.send(Command::Play);
    until("plays", || shown.is(YOUTUBE, Status::Playing)).await;
    {
        let seen = seen.lock().unwrap();
        let load = &seen.loads[0];
        assert_eq!(load["currentTime"], 1.0);
        assert_eq!(load["media"]["contentType"], "audio/wav");
        let about = &load["media"]["metadata"];
        assert_eq!(
            (&about["title"], &about["artist"]),
            (&json!(YOUTUBE), &json!("Somebody"))
        );
        assert_eq!(about["images"][0]["url"], "https://example.org/cover.jpg");
        assert_eq!(seen.bodies[0], sound(YOUTUBE));
    }

    engine.send(Command::Pause);
    until("pauses", || {
        seen.lock().unwrap().orders.contains(&"PAUSE".into())
    })
    .await;
    engine.send(Command::Seek(2500));
    engine.send(Command::Play);
    until("goes on", || shown.is(YOUTUBE, Status::Playing)).await;
    assert!(shown.now.lock().unwrap().position_ms >= 2500);
    tokio::time::sleep(Duration::from_millis(300)).await;
    seen.lock().unwrap().acts.push("pause");
    until("shows a pause from there", || {
        shown.is(YOUTUBE, Status::Paused)
    })
    .await;
    engine.send(Command::Play);

    // The end of the song leads to the next that may be cast.
    until("goes on with the queue", || shown.is(OWN, Status::Playing)).await;
    let errors = shown.errors.lock().unwrap().clone();
    assert_eq!(
        errors,
        ["Songs from Spotify cannot be cast, so 2 were skipped"]
    );
    assert_eq!(seen.lock().unwrap().bodies[1], sound(OWN));
    let old = seen.lock().unwrap().loads[0]["media"]["contentId"].clone();
    let (head, body) = fetch(old.as_str().unwrap(), "");
    assert!(
        head.starts_with("HTTP/1.1 404") && body.is_empty(),
        "{head}"
    );

    seen.lock().unwrap().acts.push("vanish");
    until("comes back", || {
        *shown.cast.lock().unwrap() == [true, false]
    })
    .await;
    until("waits", || shown.is(OWN, Status::Paused)).await;
    assert_eq!(
        *shown.errors.lock().unwrap().last().unwrap(),
        "Lost the connection to Test"
    );
    let lent = shown.lent.lock().unwrap().clone();
    assert!(lent
        .iter()
        .all(|uri| [YOUTUBE, OWN].contains(&uri.as_str())));
}

#[tokio::test(flavor = "multi_thread")]
async fn never_hands_out_spotify() {
    let seen = Shared::default();
    let (engine, shown) = play(&[SPOTIFY, COPIED, SPOTIFY]);
    engine.send(Command::SetRepeat(crate::Repeat::All));
    engine.cast(Some(device(seen.clone())));
    engine.send(Command::Play);
    until("tells", || shown.errors.lock().unwrap().len() >= 2).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    engine.cast(None);
    until("ends", || seen.lock().unwrap().ended).await;
    let seen = seen.lock().unwrap();
    assert!(seen.loads.is_empty());
    assert_eq!(seen.orders.last().unwrap(), "STOP");
    let lent = shown.lent.lock().unwrap();
    assert!(lent.iter().all(|uri| uri == COPIED), "{lent:?}");
}

#[test]
fn offers_only_what_may_be_cast() {
    let lent = Arc::new(Mutex::new(Vec::new()));
    let lend = lend(lent.clone());
    let offer = |uri: &str| Offer::new(&song(uri), &lend, &|| true).map_err(|e| e.kind());
    for uri in [SPOTIFY, "spotify:episode:4uLU6hMCjMI75M1A2tKUQC", COPIED] {
        assert_eq!(offer(uri).unwrap_err(), io::ErrorKind::PermissionDenied);
    }
    assert_eq!(*lent.lock().unwrap(), [COPIED]);
    let server = Server::start([127, 0, 0, 1].into()).unwrap();
    let urls: HashMap<_, _> = [YOUTUBE, OWN]
        .map(|uri| (uri, server.offer(offer(uri).unwrap())))
        .into();
    let whole = sound(OWN);
    let (head, body) = fetch(&urls[OWN], "Range: bytes=4-7\r\n");
    assert!(head.starts_with("HTTP/1.1 206"), "{head}");
    assert!(head.contains(&format!("Content-Range: bytes 4-7/{}\r\n", whole.len())));
    assert_eq!(body, whole[4..8]);
    let (head, _) = fetch(&urls[OWN], "Range: bytes=9999-\r\n");
    assert!(head.starts_with("HTTP/1.1 416"), "{head}");
    let base = urls[OWN].rsplit_once('/').unwrap().0;
    for path in ["/", "/etc/passwd", "/../../etc/passwd", "//"] {
        assert!(fetch(&format!("{base}{path}"), "")
            .0
            .starts_with("HTTP/1.1 404"));
    }
    server.only(Some(&urls[OWN]), None);
    assert!(fetch(&urls[YOUTUBE], "").0.starts_with("HTTP/1.1 404"));
    drop(server);
    let host = base.strip_prefix("http://").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(TcpStream::connect(host).is_err());
}

/// Behaves like a network player, on this computer: the address where it
/// describes itself, and what it was asked to do.
pub(super) fn player() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/about/me.xml", listener.local_addr().unwrap());
    let orders = Arc::new(Mutex::new(Vec::new()));
    let seen = orders.clone();
    std::thread::spawn(move || {
        let (mut state, mut position, mut since) = ("NO_MEDIA_PRESENT", 0, Instant::now());
        let mut url = String::new();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut text = String::new();
            let mut bytes = [0; 4096];
            loop {
                let length = stream.read(&mut bytes).unwrap_or(0);
                text += &String::from_utf8_lossy(&bytes[..length]);
                let whole = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("Content-Length: "));
                    body.len() >= length.unwrap().parse().unwrap()
                });
                if whole || length == 0 {
                    break;
                }
            }
            if text.is_empty() {
                continue;
            }
            let part = |name: &str| {
                let from = text.split_once(&format!("<{name}>"))?.1;
                Some(from.split_once(&format!("</{name}>"))?.0.to_string())
            };
            let elapsed = match state {
                "PLAYING" => since.elapsed().as_secs() as u32,
                _ => 0,
            };
            let now = position + elapsed;
            if now * 1000 >= SONG_MS {
                (state, position) = ("STOPPED", 0);
            }
            let action = text
                .split_once('#')
                .map(|(_, rest)| rest.split('"').next().unwrap());
            if let Some(action) = action.filter(|action| !action.starts_with("Get")) {
                seen.lock().unwrap().push(action.to_string());
            }
            let answer = match action {
                None => {
                    assert!(text.starts_with("GET /about/me.xml "), "{text}");
                    "<root><device><friendlyName>Hi-Fi &amp; more</friendlyName><UDN>uuid:1</UDN>\
                     <serviceList><service><serviceType>urn:schemas-upnp-org:service:AVTransport:1\
                     </serviceType><controlURL>play</controlURL></service><service><serviceType>\
                     urn:schemas-upnp-org:service:RenderingControl:1</serviceType>\
                     <controlURL>/loud</controlURL></service></serviceList></device></root>"
                        .to_string()
                }
                Some("SetAVTransportURI") => {
                    assert!(text.starts_with("POST /about/play "), "{text}");
                    assert!(text.contains("&lt;dc:title&gt;spotify:"));
                    url = part("CurrentURI").unwrap();
                    assert!(fetch(&url, "").0.contains("Content-Type: audio/wav"));
                    (state, position) = ("STOPPED", 0);
                    String::new()
                }
                Some("Play") => {
                    (state, since) = ("PLAYING", Instant::now());
                    String::new()
                }
                Some("Pause") => {
                    (state, position) = ("PAUSED_PLAYBACK", now);
                    String::new()
                }
                Some("Stop") => {
                    (state, position) = ("STOPPED", 0);
                    String::new()
                }
                Some("Seek") => {
                    let target = part("Target").unwrap();
                    position = target.rsplit(':').next().unwrap().parse().unwrap();
                    since = Instant::now();
                    String::new()
                }
                Some("GetTransportInfo") => {
                    format!("<CurrentTransportState>{state}</CurrentTransportState>")
                }
                Some("GetPositionInfo") => {
                    format!("<TrackURI>{url}</TrackURI><RelTime>0:00:0{now}</RelTime>")
                }
                Some("GetVolume") => "<CurrentVolume>30</CurrentVolume>".into(),
                Some(_) => String::new(),
            };
            let length = answer.len();
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n");
            let _ = stream.write_all((head + &answer).as_bytes());
        }
    });
    (url, orders)
}

#[tokio::test(flavor = "multi_thread")]
async fn plays_a_queue_on_a_network_player() {
    let (url, orders) = player();
    let target = dlna::describe(&url, [127, 0, 0, 1].into()).unwrap();
    assert_eq!(
        (target.id.as_str(), target.name.as_str()),
        ("dlna:uuid:1", "Hi-Fi & more")
    );
    let (engine, shown) = play(&[YOUTUBE, SPOTIFY, OWN]);
    engine.cast(Some(target));
    engine.send(Command::Play);
    until("plays", || shown.is(YOUTUBE, Status::Playing)).await;
    engine.send(Command::Pause);
    until("pauses", || {
        orders.lock().unwrap().contains(&"Pause".into())
    })
    .await;
    engine.send(Command::Play);
    until("goes on with the queue", || shown.is(OWN, Status::Playing)).await;
    engine.cast(None);
    until("waits here", || shown.is(OWN, Status::Paused)).await;
    until("stops there", || {
        orders.lock().unwrap().last().unwrap() == "Stop"
    })
    .await;
    let lent = shown.lent.lock().unwrap().clone();
    assert!(!lent.contains(&SPOTIFY.to_string()), "{lent:?}");
}
