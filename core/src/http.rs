//! Small blocking HTTPS helpers for the token endpoint and cover images.

use std::time::Duration;

use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::Agent;

use crate::Result;

/// Covers are a few hundred KiB; refuse anything absurd.
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
/// More than a few saves at once.
const MAX_JSON_BYTES: u64 = 64 * 1024 * 1024;

fn agent() -> Agent {
    // Also asked for things before the first connection to Spotify.
    #[cfg(feature = "rustls")]
    crate::client::choose_crypto_provider();
    let tls = if cfg!(feature = "native-tls") {
        TlsConfig::builder()
            .provider(TlsProvider::NativeTls)
            .root_certs(RootCerts::PlatformVerifier)
            .build()
    } else {
        TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::WebPki)
            .build()
    };
    Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(30)))
        // Error responses carry a JSON body worth showing.
        .http_status_as_error(false)
        .build()
        .into()
}

/// POSTs a form and returns the status code and body.
pub(crate) fn post_form(url: &str, form: &[(&str, &str)]) -> Result<(u16, String)> {
    let mut response = agent().post(url).send_form(form.iter().copied())?;
    let status = response.status().as_u16();
    Ok((status, response.body_mut().read_to_string()?))
}

/// Asks an API that speaks JSON. Without a body it is a GET, else a POST.
pub(crate) fn json(
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&serde_json::Value>,
) -> Result<(u16, String)> {
    let mut response = match body {
        None => {
            let mut request = agent().get(url);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            request.call()?
        }
        Some(body) => {
            let mut request = agent().post(url).content_type("application/json");
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            request.send(body.to_string())?
        }
    };
    let status = response.status().as_u16();
    let body = response.body_mut().with_config().limit(MAX_JSON_BYTES);
    Ok((status, body.read_to_string()?))
}

/// Follows redirects and returns the final address and page.
pub(crate) fn follow(url: &str) -> Result<(String, String)> {
    use ureq::ResponseExt;
    let mut response = agent().get(url).call()?;
    let address = response.get_uri().to_string();
    Ok((address, response.body_mut().read_to_string()?))
}

/// Whether Spotify can be reached at all. Blocking.
pub fn online() -> bool {
    agent()
        .get("https://apresolve.spotify.com/?type=accesspoint")
        .config()
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .call()
        .is_ok()
}

/// Downloads a cover image. Blocking.
pub fn fetch_image(url: &str) -> Result<Vec<u8>> {
    if let Some(own) = crate::shelf::cover(url) {
        return own;
    }
    let mut response = agent().get(url).call()?;
    if !response.status().is_success() {
        return Err(crate::Error::Other(format!(
            "cover request failed with status {}",
            response.status()
        )));
    }
    Ok(response
        .body_mut()
        .with_config()
        .limit(MAX_IMAGE_BYTES)
        .read_to_vec()?)
}

/// Bytes `from` to `end` of a file, without the last one, or nothing if the
/// server refuses. Blocking.
pub(crate) fn piece(url: &str, user_agent: &str, from: u64, end: u64) -> Result<Option<Vec<u8>>> {
    let mut response = agent()
        .get(url)
        .header("User-Agent", user_agent)
        .header("Range", format!("bytes={from}-{}", end - 1))
        .call()?;
    let status = response.status().as_u16();
    if matches!(status, 403 | 429) {
        return Ok(None);
    }
    let body = response.body_mut().with_config().limit(end - from + 1);
    let bytes = if status == 206 {
        body.read_to_vec()?
    } else {
        Vec::new()
    };
    if bytes.len() as u64 != end - from {
        return Err(crate::Error::Other(format!(
            "a part of the file is missing, status {status}"
        )));
    }
    Ok(Some(bytes))
}

/// Opens something large. Returns its length, if that is known.
pub(crate) fn open(url: &str, longest: Duration) -> Result<(Option<u64>, impl std::io::Read)> {
    let response = agent()
        .get(url)
        .config()
        .timeout_global(Some(longest))
        .build()
        .call()?;
    if !response.status().is_success() {
        let status = response.status();
        return Err(crate::Error::Other(format!(
            "the download failed with status {status}"
        )));
    }
    let body = response.into_body();
    Ok((body.content_length(), body.into_reader()))
}

/// An answer of an API that limits how often it is asked.
pub(crate) struct Limited {
    pub status: u16,
    pub body: String,
    /// Requests left until the limit starts over.
    pub remaining: Option<u64>,
    /// Seconds until then.
    pub reset_in: Option<u64>,
}

/// Like [`json`], with what the server says about its limit.
pub(crate) fn json_limited(
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&serde_json::Value>,
) -> Result<Limited> {
    let mut response = match body {
        None => {
            let mut request = agent().get(url);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            request.call()?
        }
        Some(body) => {
            let mut request = agent().post(url).content_type("application/json");
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            request.send(body.to_string())?
        }
    };
    let number = |name: &str| -> Option<u64> {
        let value = response.headers().get(name)?;
        value.to_str().ok()?.trim().parse().ok()
    };
    let remaining = number("x-ratelimit-remaining");
    let reset_in = number("x-ratelimit-reset-in");
    Ok(Limited {
        status: response.status().as_u16(),
        remaining,
        reset_in,
        body: response.body_mut().read_to_string()?,
    })
}
