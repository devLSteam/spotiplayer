//! Asking Spotify in JSON. None of these addresses are documented: they are
//! the ones its web player uses, so any of them may stop to work. The answers
//! are read with care, and what is missing is left out.

use http::header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE};
use http::Method;
use librespot_core::spclient::RequestOptions;
use serde_json::{json, Value};

use crate::client::Client;
use crate::error::{Error, Result};

const PARTNER: &str = "https://api-partner.spotify.com";

/// A request that Spotify keeps under a name and a hash. A new web player may
/// bring new hashes, which is why they are all in one place.
pub(crate) struct Query {
    name: &'static str,
    hash: &'static str,
}

pub(crate) const BROWSE_ALL: Query = Query {
    name: "browseAll",
    hash: "dbd8b55e09a58afc52eab438bc228ba28fd72ac2f2148c6c26354980e4579001",
};
pub(crate) const BROWSE_PAGE: Query = Query {
    name: "browsePage",
    hash: "b59fec47e2f28e739e0932e3213132c4feea2d7b0c931872d7d636e83f9d4796",
};
pub(crate) const CANVAS: Query = Query {
    name: "canvas",
    hash: "575138ab27cd5c1b3e54da54d0a7cc8d85485402de26340c2145f0f6bb5e7a9f",
};

fn unknown() -> Error {
    Error::Other("Spotify sent an answer this app does not know".into())
}

/// A field, however its name is written: `image_url` also finds `imageUrl`.
pub(crate) fn field<'a>(value: &'a Value, name: &str) -> &'a Value {
    let found = &value[name];
    if !found.is_null() || !name.contains('_') {
        return found;
    }
    let mut camel = String::with_capacity(name.len());
    for (index, part) in name.split('_').enumerate() {
        let mut chars = part.chars();
        match chars.next() {
            Some(first) if index > 0 => camel.push(first.to_ascii_uppercase()),
            Some(first) => camel.push(first),
            None => {}
        }
        camel.extend(chars);
    }
    &value[camel.as_str()]
}

pub(crate) fn text(value: &Value, name: &str) -> String {
    field(value, name).as_str().unwrap_or_default().to_string()
}

/// Numbers may come as texts.
pub(crate) fn number(value: &Value, name: &str) -> u64 {
    let value = field(value, name);
    let written = || value.as_str().and_then(|text| text.parse().ok());
    value.as_u64().or_else(written).unwrap_or_default()
}

pub(crate) fn flag(value: &Value, name: &str) -> bool {
    field(value, name).as_bool().unwrap_or_default()
}

pub(crate) fn list<'a>(value: &'a Value, name: &str) -> &'a [Value] {
    field(value, name).as_array().map_or(&[], Vec::as_slice)
}

/// The address of a picture, which may be written in several ways.
pub(crate) fn picture(address: &str) -> Option<String> {
    match address.strip_prefix("spotify:image:") {
        Some(id) => Some(format!("https://i.scdn.co/image/{id}")),
        None => address.starts_with("https://").then(|| address.to_string()),
    }
}

/// Only what cannot change the address of a request.
pub(crate) fn is_token(text: &str) -> bool {
    let known = |c: char| c.is_ascii_alphanumeric() || "-_.~=".contains(c);
    !text.is_empty() && !text.starts_with('.') && text.chars().all(known)
}

/// The id at the end of an address such as `spotify:playlist:id`.
pub(crate) fn id_in<'a>(uri: &'a str, kind: &str) -> Result<&'a str> {
    let id = uri
        .strip_prefix("spotify:")
        .and_then(|rest| rest.strip_prefix(kind))
        .and_then(|rest| rest.strip_prefix(':'));
    id.filter(|id| is_token(id))
        .ok_or_else(|| Error::Unsupported(format!("This is not a {kind}: {uri}")))
}

impl Client {
    /// Asks once if there is a change in it, as a repeated one may count
    /// twice.
    pub(crate) async fn json(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        self.json_with(method, path, body, HeaderMap::new()).await
    }

    pub(crate) async fn json_with(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        mut headers: HeaderMap,
    ) -> Result<Value> {
        let json = HeaderValue::from_static("application/json");
        headers.insert(ACCEPT, json.clone());
        if body.is_some() {
            headers.insert(CONTENT_TYPE, json);
        }
        let options = RequestOptions {
            once: method != Method::GET,
            metrics: false,
            salt: false,
            ..Default::default()
        };
        self.send(method, path, headers, body, &options).await
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        headers: HeaderMap,
        body: Option<Value>,
        options: &RequestOptions,
    ) -> Result<Value> {
        let body = body.map(|body| body.to_string());
        let body = body.as_deref().map(str::as_bytes);
        let answer = self
            .session
            .spclient()
            .request_with_options(&method, path, Some(headers), body, options)
            .await?;
        if answer.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&answer).map_err(|_| unknown())
    }

    pub(crate) async fn query(&self, query: &Query, variables: Value) -> Result<Value> {
        let mut headers = HeaderMap::new();
        let json = HeaderValue::from_static("application/json");
        headers.insert(ACCEPT, json.clone());
        headers.insert(CONTENT_TYPE, json);
        let body = json!({
            "operationName": query.name,
            "variables": variables,
            "extensions": {
                "persistedQuery": { "version": 1, "sha256Hash": query.hash },
            },
        });
        let options = RequestOptions {
            base_url: Some(PARTNER),
            metrics: false,
            salt: false,
            ..Default::default()
        };
        let path = "/pathfinder/v2/query";
        let answer = self
            .send(Method::POST, path, headers, Some(body), &options)
            .await?;
        data(answer)
    }
}

fn data(mut answer: Value) -> Result<Value> {
    let data = answer.get_mut("data").map(Value::take).unwrap_or_default();
    if data.is_object() {
        return Ok(data);
    }
    let problem = answer["errors"][0]["message"].as_str().unwrap_or_default();
    log::warn!("query refused: {problem}");
    Err(match problem.contains("PersistedQueryNotFound") {
        true => Error::Unavailable("Spotify has changed this, the app needs an update".into()),
        false => unknown(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_fields_in_both_spellings() {
        let value = json!({ "imageUrl": "a", "follower_count": "12", "isNew": true });
        assert_eq!(text(&value, "image_url"), "a");
        assert_eq!(number(&value, "follower_count"), 12);
        assert!(flag(&value, "is_new"));
        assert!(list(&value, "none").is_empty());
        assert_eq!(text(&value, "none_at_all"), "");
    }

    #[test]
    fn says_what_went_wrong() {
        let old = json!({ "errors": [{ "message": "PersistedQueryNotFound" }] });
        assert!(data(old).unwrap_err().to_string().contains("update"));
        assert!(data(json!([])).is_err());
        assert!(data(json!({ "data": {} })).is_ok());
    }

    #[test]
    fn lets_no_strange_ids_into_addresses() {
        assert_eq!(id_in("spotify:playlist:ab1", "playlist").unwrap(), "ab1");
        for bad in [
            "spotify:playlist:../x",
            "spotify:playlist:",
            "spotify:album:ab1",
            "x",
        ] {
            assert!(id_in(bad, "playlist").is_err(), "{bad}");
        }
        assert_eq!(
            picture("spotify:image:ab").as_deref(),
            Some("https://i.scdn.co/image/ab")
        );
        assert_eq!(picture("file:///x"), None);
    }
}
