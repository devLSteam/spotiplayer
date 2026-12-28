//! The short moving pictures that artists add to their songs.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::client::Client;
use crate::error::Result;
use crate::web::{text, CANVAS};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Canvas {
    pub url: String,
    /// Otherwise it is a picture that stands still.
    pub moving: bool,
}

fn read(data: &Value) -> Option<Canvas> {
    let canvas = &data["trackUnion"]["canvas"];
    let (url, kind) = (text(canvas, "url"), text(canvas, "type"));
    // Nothing from anywhere else is played.
    let host = url.strip_prefix("https://")?.split('/').next()?;
    let known = host.ends_with(".scdn.co") || host.ends_with(".spotifycdn.com");
    known.then(|| Canvas {
        moving: kind.starts_with("VIDEO"),
        url,
    })
}

impl Client {
    pub async fn canvas(&self, track: &str) -> Result<Option<Canvas>> {
        let data = self.query(&CANVAS, json!({ "trackUri": track })).await?;
        Ok(read(&data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_pictures_of_spotify() {
        let canvas = |url: &str| {
            let canvas = json!({ "url": url, "type": "VIDEO_LOOPING" });
            read(&json!({ "trackUnion": { "canvas": canvas } }))
        };
        assert!(canvas("https://canvaz.scdn.co/a.mp4").unwrap().moving);
        assert_eq!(canvas("https://example.org/a.mp4"), None);
        assert_eq!(canvas("http://canvaz.scdn.co/a.mp4"), None);
        assert_eq!(read(&json!({ "trackUnion": { "canvas": null } })), None);
    }
}
