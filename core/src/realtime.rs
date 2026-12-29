//! A channel of Supabase Realtime: what one device says, all others in it
//! hear. Stays connected until it is dropped.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use url::Url;

use crate::auth::unix_now;
use crate::{Error, Result};

const BEAT: Duration = Duration::from_secs(20);
/// Nothing at all came for so long.
const DEAD: Duration = Duration::from_secs(50);
const JOIN: Duration = Duration::from_secs(12);
const RETRY: (Duration, Duration) = (Duration::from_secs(2), Duration::from_secs(120));
/// So many seconds before it ends, the token is renewed.
const EARLY: u64 = 120;
const EVENT: &str = "m";
const LONGEST: usize = 16 * 1024;

/// Where a channel is and what lets this device in.
pub struct Way {
    pub server: String,
    pub key: String,
    pub topic: String,
    /// Of the user. Channels without one are open to everybody.
    pub token: Option<String>,
    /// Unix seconds.
    pub until: u64,
}

/// Asks for the way, blocking, each time it is needed.
pub type Find = Arc<dyn Fn() -> Result<Way> + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum Heard {
    Joined,
    Said(Value),
    /// It tries again by itself.
    Lost,
}

pub struct Channel(UnboundedSender<Value>);

impl Channel {
    pub fn join(find: Find, heard: impl Fn(Heard) + Send + 'static) -> Self {
        // This can be the first connection, before the one to Spotify.
        #[cfg(feature = "rustls")]
        crate::client::choose_crypto_provider();

        let (sender, mut wanted) = unbounded_channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match runtime {
                Ok(runtime) => runtime.block_on(stay(&find, &mut wanted, &heard)),
                Err(e) => log::warn!("no connection between devices: {e}"),
            }
        });
        Self(sender)
    }

    /// One that is open to everybody who knows its name.
    pub fn open(topic: &str, heard: impl Fn(Heard) + Send + 'static) -> Self {
        let topic = topic.to_string();
        let find = move || Ok(crate::cloud::open_way(&topic));
        Self::join(Arc::new(find), heard)
    }

    /// Lost if there is no connection.
    pub fn say(&self, what: Value) {
        let _ = self.0.send(what);
    }
}

async fn stay(find: &Find, wanted: &mut UnboundedReceiver<Value>, heard: &impl Fn(Heard)) {
    let mut wait = RETRY.0;
    loop {
        let mut joined = false;
        let on = |what: Heard| {
            joined |= what == Heard::Joined;
            heard(what);
        };
        match talk(find, wanted, on).await {
            Ok(()) => return,
            Err(e) => log::info!("the connection between devices ended: {e}"),
        }
        if joined {
            heard(Heard::Lost);
            wait = RETRY.0;
        }
        // What was said in the meantime is old by then.
        let again = Instant::now() + wait;
        loop {
            match tokio::time::timeout_at(again, wanted.recv()).await {
                Ok(Some(_)) => {}
                Ok(None) => return,
                Err(_) => break,
            }
        }
        wait = (wait * 2).min(RETRY.1);
    }
}

async fn ask(find: &Find) -> Result<Way> {
    let find = find.clone();
    tokio::task::spawn_blocking(move || find())
        .await
        .map_err(|e| Error::Other(e.to_string()))?
}

fn failed(e: impl std::fmt::Display) -> Error {
    Error::Other(e.to_string())
}

/// The proxy that all other requests use, too.
fn proxy() -> Option<Url> {
    let names = ["https_proxy", "HTTPS_PROXY", "ALL_PROXY"];
    let value = names.iter().find_map(|name| std::env::var(name).ok())?;
    let url = Url::parse(&value).ok()?;
    (url.scheme() == "http").then_some(url)
}

/// Until nobody wants to say anything any more, which is fine, or the
/// connection ends, which is not.
async fn talk(
    find: &Find,
    wanted: &mut UnboundedReceiver<Value>,
    mut heard: impl FnMut(Heard),
) -> Result<()> {
    let mut way = ask(find).await?;
    let address = format!("{}?apikey={}&vsn=1.0.0", way.server, way.key);
    let url = Url::parse(&address).map_err(failed)?;
    let host = url.host_str().unwrap_or_default();
    let port = url.port_or_known_default().unwrap_or(443);
    let stream = librespot_core::socket::connect(host, port, proxy().as_ref()).await?;
    let _ = stream.set_nodelay(true);
    // Errors do not show the address, as it has the key in it.
    let socket = tokio::time::timeout(
        JOIN,
        tokio_tungstenite::client_async_tls(address.as_str(), stream),
    );
    let socket = socket.await.map_err(failed)?.map_err(failed)?.0;
    let (mut out, mut from) = socket.split();

    let topic = format!("realtime:{}", way.topic);
    let mut count = 1;
    let join = json!({
        "topic": topic, "event": "phx_join", "ref": "1", "join_ref": "1",
        "payload": {
            "config": {
                "broadcast": {"ack": false, "self": false},
                "presence": {"enabled": false},
                "private": way.token.is_some(),
            },
            "access_token": way.token,
        },
    });
    let text = |value: Value| Message::text(value.to_string());
    out.send(text(join)).await.map_err(failed)?;

    let begun = Instant::now();
    let mut last = begun;
    let mut joined = false;
    let mut beat = tokio::time::interval(BEAT);
    beat.tick().await;
    loop {
        let limit = if joined { last + DEAD } else { begun + JOIN };
        let mut send = |topic: &str, event: &str, payload: Value| {
            count += 1;
            text(json!({
                "topic": topic, "event": event, "payload": payload,
                "ref": count.to_string(), "join_ref": "1",
            }))
        };
        tokio::select! {
            () = tokio::time::sleep_until(limit) => return Err(failed("no answer")),
            what = wanted.recv() => {
                let Some(what) = what else {
                    let _ = out.close().await;
                    return Ok(());
                };
                if joined {
                    let what = json!({"type": "broadcast", "event": EVENT, "payload": what});
                    out.send(send(&topic, "broadcast", what)).await.map_err(failed)?;
                }
            }
            _ = beat.tick() => {
                out.send(send("phoenix", "heartbeat", json!({}))).await.map_err(failed)?;
                if way.token.is_some() && way.until < unix_now() + EARLY {
                    way = ask(find).await?;
                    let token = json!({"access_token": way.token});
                    out.send(send(&topic, "access_token", token)).await.map_err(failed)?;
                }
            }
            message = from.next() => {
                let message = message.ok_or_else(|| failed("closed"))?.map_err(failed)?;
                last = Instant::now();
                let Message::Text(message) = message else {
                    continue;
                };
                if message.len() > LONGEST {
                    continue;
                }
                let Ok(message) = serde_json::from_str::<Value>(&message) else {
                    continue;
                };
                if message["topic"] != topic.as_str() {
                    continue;
                }
                let payload = &message["payload"];
                match message["event"].as_str().unwrap_or_default() {
                    "phx_reply" if message["ref"] == "1" => {
                        if payload["status"] != "ok" {
                            let why = payload["response"]["reason"].as_str();
                            return Err(failed(why.unwrap_or("refused")));
                        }
                        joined = true;
                        heard(Heard::Joined);
                    }
                    "phx_close" | "phx_error" => return Err(failed("the server ended it")),
                    "broadcast" if payload["event"] == EVENT => {
                        heard(Heard::Said(payload["payload"].clone()));
                    }
                    _ => {}
                }
            }
        }
    }
}
