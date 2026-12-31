//! The part of the Cast protocol that plays a song: JSON in small protobuf
//! messages over TLS, with the player that every device brings along.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde_json::{json, Value};

use super::{Heard, Media, Remote};

/// The default media receiver.
const APP: &str = "CC1AD845";
const SENDER: &str = "sender-0";
const RECEIVER: &str = "receiver-0";
const CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
const HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
const CONTROL: &str = "urn:x-cast:com.google.cast.receiver";
const MEDIA: &str = "urn:x-cast:com.google.cast.media";

const PATIENCE: Duration = Duration::from_secs(5);
/// Devices may have to wake up first.
const LAUNCH: Duration = Duration::from_secs(20);
const TICK: Duration = Duration::from_millis(100);
const PING: Duration = Duration::from_secs(5);
/// Without any word for so long, it is gone.
const SILENCE: Duration = Duration::from_secs(16);
/// The protocol allows 64 KiB.
const LONGEST: usize = 128 * 1024;

/// Devices have certificates of their own that nobody else vouches for. All
/// that goes there is what to play.
#[derive(Debug)]
struct AnyDevice(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyDevice {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Message {
    pub source: String,
    pub destination: String,
    pub namespace: String,
    pub payload: String,
}

fn put_number(out: &mut Vec<u8>, mut number: u64) {
    while number > 0x7f {
        out.push(number as u8 | 0x80);
        number >>= 7;
    }
    out.push(number as u8);
}

fn take_number(bytes: &mut &[u8]) -> Option<u64> {
    let mut number = 0;
    for shift in (0..64).step_by(7) {
        let (first, rest) = bytes.split_first()?;
        *bytes = rest;
        number |= u64::from(first & 0x7f) << shift;
        if first & 0x80 == 0 {
            return Some(number);
        }
    }
    None
}

impl Message {
    /// With its length in front.
    pub fn encode(&self) -> Vec<u8> {
        // The version of the protocol.
        let mut out = vec![0, 0, 0, 0, 1 << 3, 0];
        let texts = [&self.source, &self.destination, &self.namespace];
        for (field, text) in (2..).zip(texts) {
            out.push(field << 3 | 2);
            put_number(&mut out, text.len() as u64);
            out.extend(text.as_bytes());
        }
        // The payload is text.
        out.extend([5 << 3, 0, 6 << 3 | 2]);
        put_number(&mut out, self.payload.len() as u64);
        out.extend(self.payload.as_bytes());
        let length = (out.len() - 4) as u32;
        out[..4].copy_from_slice(&length.to_be_bytes());
        out
    }

    /// Without the length.
    pub fn decode(mut bytes: &[u8]) -> Option<Self> {
        let mut message = Self::default();
        while !bytes.is_empty() {
            let key = take_number(&mut bytes)?;
            if key & 7 == 0 {
                take_number(&mut bytes)?;
                continue;
            }
            if key & 7 != 2 {
                return None;
            }
            let length = usize::try_from(take_number(&mut bytes)?).ok()?;
            let (value, rest) = bytes.split_at_checked(length)?;
            bytes = rest;
            let place = match key >> 3 {
                2 => &mut message.source,
                3 => &mut message.destination,
                4 => &mut message.namespace,
                6 => &mut message.payload,
                _ => continue,
            };
            *place = String::from_utf8(value.to_vec()).ok()?;
        }
        Some(message)
    }

    /// Takes the first whole message out of what was received.
    pub fn take(received: &mut Vec<u8>) -> io::Result<Option<Self>> {
        let Some(length) = received.first_chunk::<4>() else {
            return Ok(None);
        };
        let length = u32::from_be_bytes(*length) as usize;
        if length > LONGEST {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if received.len() < 4 + length {
            return Ok(None);
        }
        let message = Self::decode(&received[4..4 + length]);
        received.drain(..4 + length);
        message.map(Some).ok_or(io::ErrorKind::InvalidData.into())
    }
}

pub(super) struct Chromecast {
    stream: StreamOwned<ClientConnection, TcpStream>,
    here: IpAddr,
    received: Vec<u8>,
    request: u64,
    /// The app that plays there: its session, and where to reach it.
    app: Option<(String, String)>,
    /// The song that plays there.
    media: Option<i64>,
    /// The one before, which still may have something to say.
    gone: Option<i64>,
    /// The request that loads the song, or 0, and the address of the song.
    loading: u64,
    url: String,
    /// A song that is not wanted any more, but may not have begun yet.
    unwanted: String,
    volume: Option<f32>,
    pinged: Instant,
    heard: Instant,
}

impl Chromecast {
    /// Also starts the player there. Blocks until it is ready.
    pub fn connect(address: SocketAddr) -> io::Result<Self> {
        // The other library does not build for all systems.
        #[allow(deprecated)]
        let provider = Arc::new(ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyDevice(provider)))
            .with_no_client_auth();
        let connection = ClientConnection::new(Arc::new(config), address.ip().into());
        let tcp = TcpStream::connect_timeout(&address, PATIENCE)?;
        tcp.set_nodelay(true)?;
        tcp.set_read_timeout(Some(PATIENCE))?;
        tcp.set_write_timeout(Some(PATIENCE))?;
        let here = tcp.local_addr()?.ip();
        let mut stream = StreamOwned::new(connection.map_err(io::Error::other)?, tcp);
        while stream.conn.is_handshaking() {
            stream.conn.complete_io(&mut stream.sock)?;
        }
        stream.sock.set_read_timeout(Some(TICK))?;
        let mut new = Self {
            stream,
            here,
            received: Vec::new(),
            request: 0,
            app: None,
            media: None,
            gone: None,
            loading: 0,
            url: String::new(),
            unwanted: String::new(),
            volume: None,
            pinged: Instant::now(),
            heard: Instant::now(),
        };
        new.send(RECEIVER, CONNECTION, &json!({ "type": "CONNECT" }))?;
        new.ask(RECEIVER, CONTROL, json!({ "type": "LAUNCH", "appId": APP }))?;
        let begun = Instant::now();
        while new.app.is_none() {
            if begun.elapsed() > LAUNCH {
                return Err(io::ErrorKind::TimedOut.into());
            }
            new.receive()?;
        }
        Ok(new)
    }

    fn send(&mut self, to: &str, namespace: &str, payload: &Value) -> io::Result<()> {
        let message = Message {
            source: SENDER.into(),
            destination: to.into(),
            namespace: namespace.into(),
            payload: payload.to_string(),
        };
        self.stream.write_all(&message.encode())?;
        self.stream.flush()
    }

    /// Returns the number of the request.
    fn ask(&mut self, to: &str, namespace: &str, mut payload: Value) -> io::Result<u64> {
        self.request += 1;
        payload["requestId"] = self.request.into();
        self.send(to, namespace, &payload)?;
        Ok(self.request)
    }

    fn ask_app(&mut self, payload: Value) -> io::Result<u64> {
        let app = self.app.as_ref().map(|(_, app)| app.clone());
        self.ask(&app.ok_or(io::ErrorKind::NotConnected)?, MEDIA, payload)
    }

    /// About the song that plays, if there is one.
    fn ask_song(&mut self, mut payload: Value) -> io::Result<()> {
        if let Some(media) = self.media {
            payload["mediaSessionId"] = media.into();
            self.ask_app(payload)?;
        }
        Ok(())
    }

    fn receive(&mut self) -> io::Result<Vec<Heard>> {
        if self.pinged.elapsed() > PING {
            self.pinged = Instant::now();
            self.send(RECEIVER, HEARTBEAT, &json!({ "type": "PING" }))?;
            if self.app.is_some() {
                // So the position stays right.
                self.ask_app(json!({ "type": "GET_STATUS" }))?;
            }
        }
        let mut bytes = [0; 4096];
        match self.stream.read(&mut bytes) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(length) => {
                self.heard = Instant::now();
                self.received.extend_from_slice(&bytes[..length]);
            }
            Err(e) => match e.kind() {
                io::ErrorKind::WouldBlock
                | io::ErrorKind::TimedOut
                | io::ErrorKind::Interrupted => {}
                _ => return Err(e),
            },
        }
        if self.heard.elapsed() > SILENCE {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let mut heard = Vec::new();
        while let Some(message) = Message::take(&mut self.received)? {
            self.read(&message, &mut heard)?;
        }
        Ok(heard)
    }

    fn read(&mut self, message: &Message, heard: &mut Vec<Heard>) -> io::Result<()> {
        let Ok(payload) = serde_json::from_str::<Value>(&message.payload) else {
            return Ok(());
        };
        let kind = payload["type"].as_str().unwrap_or_default();
        let from_app = |app: &(String, String)| app.1 == message.source;
        match (message.namespace.as_str(), kind) {
            (HEARTBEAT, "PING") => {
                self.send(&message.source, HEARTBEAT, &json!({ "type": "PONG" }))?;
            }
            (CONNECTION, "CLOSE") if self.app.as_ref().is_some_and(from_app) => {
                heard.push(Heard::Gone);
            }
            (CONTROL, "LAUNCH_ERROR") => return Err(io::ErrorKind::ConnectionRefused.into()),
            (CONTROL, "RECEIVER_STATUS") => self.read_receiver(&payload["status"], heard)?,
            (MEDIA, "MEDIA_STATUS") => {
                for status in payload["status"].as_array().into_iter().flatten() {
                    heard.extend(self.read_song(status)?);
                }
            }
            (MEDIA, "LOAD_FAILED") if payload["requestId"] == self.loading => {
                heard.push(Heard::Failed);
            }
            _ => {}
        }
        Ok(())
    }

    fn read_receiver(&mut self, status: &Value, heard: &mut Vec<Heard>) -> io::Result<()> {
        let volume = status["volume"]["level"].as_f64().map(|level| level as f32);
        if volume.is_some() && volume != self.volume {
            self.volume = volume;
            heard.extend(volume.map(Heard::Volume));
        }
        let text = |value: &Value| value.as_str().map(str::to_string);
        let mut apps = status["applications"].as_array().into_iter().flatten();
        if let Some((session, _)) = &self.app {
            if !apps.any(|app| app["sessionId"] == **session) {
                heard.push(Heard::Gone);
            }
            return Ok(());
        }
        let Some(app) = apps.find(|app| app["appId"] == APP) else {
            return Ok(());
        };
        if let (Some(session), Some(at)) = (text(&app["sessionId"]), text(&app["transportId"])) {
            self.send(&at, CONNECTION, &json!({ "type": "CONNECT" }))?;
            self.app = Some((session, at));
        }
        Ok(())
    }

    fn read_song(&mut self, status: &Value) -> io::Result<Option<Heard>> {
        let Some(id) = status["mediaSessionId"].as_i64() else {
            return Ok(None);
        };
        if self.gone == Some(id) {
            return Ok(None);
        }
        if self.media != Some(id) {
            // Only some messages tell what it is about.
            match status["media"]["contentId"].as_str() {
                Some(url) if self.loading > 0 && url == self.url => self.media = Some(id),
                Some(url) if url == self.unwanted => {
                    self.gone = Some(id);
                    self.ask_app(json!({ "type": "STOP", "mediaSessionId": id }))?;
                    return Ok(None);
                }
                Some(_) => return Ok(Some(Heard::Gone)),
                None => return Ok(None),
            }
        }
        Ok(self.state_of(status))
    }

    fn state_of(&mut self, status: &Value) -> Option<Heard> {
        let position = status["currentTime"].as_f64().unwrap_or_default();
        let position_ms = (position.max(0.0) * 1000.0) as u32;
        match status["playerState"].as_str()? {
            "PLAYING" => Some(Heard::State {
                playing: true,
                position_ms,
            }),
            "PAUSED" => Some(Heard::State {
                playing: false,
                position_ms,
            }),
            "IDLE" => {
                let heard = match status["idleReason"].as_str()? {
                    "FINISHED" => Heard::Ended,
                    "ERROR" => Heard::Failed,
                    _ => Heard::Gone,
                };
                self.forget_song();
                Some(heard)
            }
            _ => None,
        }
    }

    fn forget_song(&mut self) {
        let url = std::mem::take(&mut self.url);
        if self.media.is_none() && self.loading > 0 {
            self.unwanted = url;
        }
        self.gone = self.media.take().or(self.gone);
        self.loading = 0;
    }
}

impl Remote for Chromecast {
    fn here(&self) -> IpAddr {
        self.here
    }

    fn load(&mut self, media: &Media, position_ms: u32, play: bool) -> io::Result<()> {
        self.forget_song();
        self.url.clone_from(&media.url);
        let images: Vec<Value> = media
            .cover
            .iter()
            .map(|url| json!({ "url": url }))
            .collect();
        let session = self.app.as_ref().map(|(session, _)| session.clone());
        self.loading = self.ask_app(json!({
            "type": "LOAD",
            "sessionId": session,
            "autoplay": play,
            "currentTime": f64::from(position_ms) / 1000.0,
            "media": {
                "contentId": media.url,
                "contentType": media.kind,
                "streamType": "BUFFERED",
                "duration": (media.duration_ms > 0).then(|| f64::from(media.duration_ms) / 1000.0),
                "metadata": {
                    // A song.
                    "metadataType": 3,
                    "title": media.title,
                    "artist": media.artist,
                    "images": images,
                },
            },
        }))?;
        Ok(())
    }

    fn play(&mut self) -> io::Result<()> {
        self.ask_song(json!({ "type": "PLAY" }))
    }

    fn pause(&mut self) -> io::Result<()> {
        self.ask_song(json!({ "type": "PAUSE" }))
    }

    fn seek(&mut self, position_ms: u32) -> io::Result<()> {
        let to = f64::from(position_ms) / 1000.0;
        self.ask_song(json!({ "type": "SEEK", "currentTime": to }))
    }

    fn stop(&mut self) -> io::Result<()> {
        self.ask_song(json!({ "type": "STOP" }))?;
        self.forget_song();
        Ok(())
    }

    fn set_volume(&mut self, volume: f32) -> io::Result<()> {
        self.volume = Some(volume);
        let volume = json!({ "level": volume });
        let order = json!({ "type": "SET_VOLUME", "volume": volume });
        self.ask(RECEIVER, CONTROL, order).map(drop)
    }

    fn listen(&mut self) -> io::Result<Vec<Heard>> {
        self.receive()
    }

    fn leave(&mut self) {
        if let Some((session, _)) = self.app.take() {
            let order = json!({ "type": "STOP", "sessionId": session });
            let _ = self.ask(RECEIVER, CONTROL, order);
        }
        self.stream.conn.send_close_notify();
        let _ = self.stream.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_way() {
        let message = Message {
            source: SENDER.into(),
            destination: RECEIVER.into(),
            namespace: MEDIA.into(),
            payload: "ä".repeat(200),
        };
        let mut bytes = message.encode();
        let whole = bytes.clone();
        bytes.truncate(100);
        assert_eq!(Message::take(&mut bytes).unwrap(), None);
        bytes.extend(&whole[100..]);
        bytes.push(0);
        assert_eq!(Message::take(&mut bytes).unwrap(), Some(message));
        assert_eq!(bytes, [0]);
        assert!(Message::take(&mut vec![0xff; 8]).is_err());
        assert_eq!(Message::decode(&[0x12, 0xff, 1]), None);
    }
}
