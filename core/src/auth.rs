//! OAuth (Authorization Code + PKCE), token cache and refresh. All blocking.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::redirect::{random_text, Challenge, Redirect};
use crate::vault::Secret;
use crate::{http, Error, Result};

/// spotifast's playback application — a Spotify "playback" client, which
/// supports OAuth Authorization Code + PKCE without a client secret and the
/// `streaming` scope needed for audio keys.
pub(crate) const CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";
const REDIRECT_PORT: u16 = 8898;
const REDIRECT_PATH: &str = "/login";
const SCOPES: &str = "streaming";
const TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
/// How long the user has to unlock the keyring.
const UNLOCKING: Duration = Duration::from_secs(30);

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
    kept: Secret,
}

impl Auth {
    pub fn new(path: PathBuf) -> Self {
        Self {
            kept: Secret::new(path),
        }
    }

    /// Does not open what is sealed, so it is quick.
    pub fn is_signed_in(&self) -> bool {
        self.kept.exists::<StoredToken>()
    }

    pub fn sign_out(&self) -> Result<()> {
        self.kept.remove()
    }

    /// Returns a valid access token, signing in or refreshing as needed.
    pub fn access_token(
        &self,
        force_login: bool,
        cancel: &CancellationToken,
        prompt: &dyn Fn(Prompt),
    ) -> Result<String> {
        if !force_login {
            // Others wait, so that only one of them renews the token.
            let held = self.kept.hold();
            if let Some(token) = held.load::<StoredToken>(UNLOCKING)? {
                if token.expires_at > unix_now() + 60 {
                    return Ok(token.access_token);
                }
                if let Some(refresh) = token.refresh_token.as_deref() {
                    match refresh_tokens(refresh) {
                        Ok(fresh) => {
                            held.save(&fresh)?;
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
        self.kept.save(&token)?;
        Ok(token.access_token)
    }
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn redirect() -> String {
    format!("http://127.0.0.1:{REDIRECT_PORT}{REDIRECT_PATH}")
}

/// What a sign-in in the browser gives. Worth a token to whoever has both.
pub(crate) struct Proof {
    pub code: String,
    pub verifier: String,
}

/// Lets the user sign in with these permissions.
pub(crate) fn ask_browser(
    scopes: &str,
    cancel: &CancellationToken,
    prompt: &dyn Fn(Prompt),
) -> Result<Proof> {
    let Challenge {
        verifier,
        challenge,
    } = Challenge::new();
    let state = random_text(16);

    let redirect = redirect();
    let url = format!(
        "https://accounts.spotify.com/authorize?\
         client_id={CLIENT_ID}\
         &response_type=code\
         &redirect_uri={}\
         &code_challenge_method=S256\
         &code_challenge={challenge}\
         &state={state}\
         &scope={scopes}",
        urlencoding::encode(&redirect)
    );

    // Listen before opening the browser, so a fast redirect is not lost.
    let waiting = Redirect::listen("Spotify", REDIRECT_PORT, REDIRECT_PATH, &state)?;
    prompt(Prompt::OpenUrl(&url));
    prompt(Prompt::Waiting(&redirect));

    let code = waiting.code(cancel)?;
    Ok(Proof { code, verifier })
}

fn browser_login(cancel: &CancellationToken, prompt: &dyn Fn(Prompt)) -> Result<StoredToken> {
    let Proof { code, verifier } = ask_browser(SCOPES, cancel, prompt)?;
    let redirect = redirect();
    let json = token_request(&[
        ("client_id", CLIENT_ID),
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("redirect_uri", &redirect),
        ("code_verifier", &verifier),
    ])?;
    stored_token_from_json(&json, None)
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

    #[test]
    fn stores_and_removes_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::new(dir.path().join("x/tokens.json"));
        assert!(!auth.is_signed_in());
        let json = serde_json::json!({"access_token": "a", "expires_in": 3600});
        let token = stored_token_from_json(&json, Some("old")).unwrap();
        assert_eq!(token.refresh_token.as_deref(), Some("old"));
        auth.kept.save(&token).unwrap();
        // Still valid, so neither the network nor the browser is needed.
        let got = auth.access_token(false, &CancellationToken::new(), &|_| panic!());
        assert_eq!(got.unwrap(), "a");
        auth.sign_out().unwrap();
        auth.sign_out().unwrap();
        assert!(!auth.is_signed_in());
    }
}
