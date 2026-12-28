//! OAuth (Authorization Code + PKCE), token cache and refresh. All blocking.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::{http, Error, Result};

/// spotifast's playback application — a Spotify "playback" client, which
/// supports OAuth Authorization Code + PKCE without a client secret and the
/// `streaming` scope needed for audio keys.
pub(crate) const CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";
const REDIRECT_PORT: u16 = 8898;
const REDIRECT_PATH: &str = "/login";
const SCOPES: &str = "streaming";
const TOKEN_URL: &str = "https://accounts.spotify.com/api/token";

#[cfg(not(target_os = "android"))]
const SIGNED_IN_PAGE: &str = "<html><body><h1>Signed in to Spotify.</h1>\
     <p>You can close this tab and return to spotidownloader.</p></body></html>";
/// The link opens the app, see its manifest.
#[cfg(target_os = "android")]
const SIGNED_IN_PAGE: &str = "<html><head><meta name=\"viewport\" \
     content=\"width=device-width\"></head><body><h1>Signed in to Spotify.</h1>\
     <p><a href=\"spotidownloader://open\">Return to spotidownloader</a></p></body></html>";

#[derive(Serialize, Deserialize, Clone)]
struct StoredToken {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    /// Unix seconds at which the access token expires.
    expires_at: u64,
}

/// What the front end has to do or show during sign-in.
pub enum Prompt<'a> {
    /// Open this URL in the user's browser.
    OpenUrl(&'a str),
    /// The browser is expected to come back to this address.
    Waiting(&'a str),
    /// Something the user may want to know; sign-in continues.
    Warning(String),
}

/// Default token location, shared by all front ends.
pub fn default_token_path() -> PathBuf {
    let base = std::env::var("APPDATA")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    Path::new(&base).join("spotidownloader").join("tokens.json")
}

/// The sign-in state stored at a given path.
pub struct Auth {
    path: PathBuf,
}

impl Auth {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn is_signed_in(&self) -> bool {
        self.load().is_some()
    }

    pub fn sign_out(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Returns a valid access token, signing in or refreshing as needed.
    pub fn access_token(
        &self,
        force_login: bool,
        cancel: &CancellationToken,
        prompt: &dyn Fn(Prompt),
    ) -> Result<String> {
        if !force_login {
            if let Some(token) = self.load() {
                if token.expires_at > unix_now() + 60 {
                    return Ok(token.access_token);
                }
                if let Some(refresh) = token.refresh_token.as_deref() {
                    match refresh_tokens(refresh) {
                        Ok(fresh) => {
                            self.save(&fresh)?;
                            return Ok(fresh.access_token);
                        }
                        Err(e) => prompt(Prompt::Warning(format!(
                            "token refresh failed ({e}); signing in again…"
                        ))),
                    }
                }
            }
        }

        let token = browser_login(cancel, prompt)?;
        self.save(&token)?;
        Ok(token.access_token)
    }

    fn load(&self) -> Option<StoredToken> {
        let text = std::fs::read_to_string(&self.path).ok()?;
        serde_json::from_str::<StoredToken>(&text)
            .ok()
            .filter(|t| !t.access_token.is_empty())
    }

    fn save(&self, token: &StoredToken) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(token).map_err(|e| Error::Other(e.to_string()))?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&self.path)?;
        // `mode` only applies to new files; tighten existing ones too.
        #[cfg(unix)]
        file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        Ok(file.write_all(text.as_bytes())?)
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn random_b64url(len: usize) -> String {
    let mut buf = vec![0u8; len];
    rand::rng().fill(&mut buf[..]);
    URL_SAFE_NO_PAD.encode(buf)
}

fn browser_login(cancel: &CancellationToken, prompt: &dyn Fn(Prompt)) -> Result<StoredToken> {
    let verifier = random_b64url(32);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_b64url(16);

    let redirect = format!("http://127.0.0.1:{REDIRECT_PORT}{REDIRECT_PATH}");
    let url = format!(
        "https://accounts.spotify.com/authorize?\
         client_id={CLIENT_ID}\
         &response_type=code\
         &redirect_uri={}\
         &code_challenge_method=S256\
         &code_challenge={challenge}\
         &state={state}\
         &scope={SCOPES}",
        urlencoding::encode(&redirect)
    );

    // Listen before opening the browser, so a fast redirect is not lost.
    let listener = TcpListener::bind(("127.0.0.1", REDIRECT_PORT)).map_err(|e| {
        Error::SignIn(format!(
            "cannot wait for the sign-in on port {REDIRECT_PORT} ({e}); \
             is another sign-in still running?"
        ))
    })?;
    prompt(Prompt::OpenUrl(&url));
    prompt(Prompt::Waiting(&redirect));

    let code = wait_for_code(&listener, &state, cancel)?;
    let json = token_request(&[
        ("client_id", CLIENT_ID),
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("redirect_uri", &redirect),
        ("code_verifier", &verifier),
    ])?;
    stored_token_from_json(&json, None)
}

/// Serves the redirect address until the browser delivers the code.
fn wait_for_code(
    listener: &TcpListener,
    state: &str,
    cancel: &CancellationToken,
) -> Result<String> {
    listener.set_nonblocking(true)?;
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mut stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        // Browsers open spare connections without sending anything; one bad
        // connection must not end the sign-in.
        let Ok(target) = read_request_target(&mut stream) else {
            continue;
        };
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        if path != REDIRECT_PATH {
            write_http_response(&mut stream, "404 Not Found", "Not found");
            continue;
        }

        let params = parse_query(query);
        if params.get("state").map(String::as_str) != Some(state) {
            log::warn!("state mismatch; ignoring this redirect");
            write_http_response(&mut stream, "400 Bad Request", "state mismatch");
            continue;
        }
        if let Some(error) = params.get("error") {
            write_http_response(
                &mut stream,
                "400 Bad Request",
                "Spotify refused the sign-in",
            );
            return Err(Error::SignIn(format!(
                "Spotify refused the sign-in: {error}"
            )));
        }
        if let Some(code) = params.get("code") {
            write_http_response(&mut stream, "200 OK", SIGNED_IN_PAGE);
            return Ok(code.clone());
        }
        write_http_response(&mut stream, "400 Bad Request", "No authorization code");
    }
}

/// Reads a GET request including its headers and returns the target.
fn read_request_target(stream: &mut TcpStream) -> std::io::Result<String> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.take(64 * 1024));
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 && !line.trim_end().is_empty() {
        line.clear();
    }
    let mut words = first.split_whitespace();
    match (words.next(), words.next()) {
        (Some("GET"), Some(target)) => Ok(target.to_string()),
        _ => Err(ErrorKind::InvalidData.into()),
    }
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let decode = |s: &str| match urlencoding::decode(s) {
        Ok(decoded) => decoded.into_owned(),
        Err(_) => s.to_string(),
    };
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (decode(k), decode(v)))
        .collect()
}

fn write_http_response(stream: &mut TcpStream, status: &str, html: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{html}",
        html.len()
    );
}

fn refresh_tokens(refresh_token: &str) -> Result<StoredToken> {
    let json = token_request(&[
        ("client_id", CLIENT_ID),
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ])?;
    stored_token_from_json(&json, Some(refresh_token))
}

fn stored_token_from_json(
    json: &serde_json::Value,
    previous_refresh: Option<&str>,
) -> Result<StoredToken> {
    let access_token = json["access_token"]
        .as_str()
        .ok_or_else(|| Error::SignIn("Spotify did not return an access token".into()))?
        .to_string();
    // A refresh response may omit the refresh token; keep the old one then.
    let refresh_token = json["refresh_token"]
        .as_str()
        .or(previous_refresh)
        .map(str::to_string);
    let expires_in = json["expires_in"].as_u64().unwrap_or(3600);
    Ok(StoredToken {
        access_token,
        refresh_token,
        expires_at: unix_now() + expires_in,
    })
}

fn token_request(form: &[(&str, &str)]) -> Result<serde_json::Value> {
    let (status, body) = http::post_form(TOKEN_URL, form)?;
    // Do not echo the body: it may contain tokens.
    let json: serde_json::Value = serde_json::from_str(&body)
        .map_err(|_| Error::SignIn(format!("unreadable token response (status {status})")))?;
    if status >= 400 {
        let detail = json["error_description"]
            .as_str()
            .or_else(|| json["error"].as_str())
            .unwrap_or("sign in again");
        return Err(Error::SignIn(format!(
            "Spotify rejected the token request ({status}): {detail}"
        )));
    }
    Ok(json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(port: u16, target: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(stream, "GET {target} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn accepts_only_the_matching_redirect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server =
            std::thread::spawn(move || wait_for_code(&listener, "good", &CancellationToken::new()));
        assert!(request(port, "/favicon.ico").contains("404"));
        assert!(request(port, "/login?code=evil&state=bad").contains("400"));
        assert!(request(port, "/login?code=a%2Fb&state=good").contains("200 OK"));
        assert_eq!(server.join().unwrap().unwrap(), "a/b");
    }

    #[test]
    fn waiting_can_be_cancelled() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(matches!(
            wait_for_code(&listener, "s", &cancel),
            Err(Error::Cancelled)
        ));
    }

    #[test]
    fn stores_and_removes_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::new(dir.path().join("x/tokens.json"));
        assert!(!auth.is_signed_in());
        let json = serde_json::json!({"access_token": "a", "expires_in": 3600});
        let token = stored_token_from_json(&json, Some("old")).unwrap();
        assert_eq!(token.refresh_token.as_deref(), Some("old"));
        auth.save(&token).unwrap();
        // Still valid, so neither the network nor the browser is needed.
        let got = auth.access_token(false, &CancellationToken::new(), &|_| panic!());
        assert_eq!(got.unwrap(), "a");
        auth.sign_out().unwrap();
        auth.sign_out().unwrap();
        assert!(!auth.is_signed_in());
    }
}
