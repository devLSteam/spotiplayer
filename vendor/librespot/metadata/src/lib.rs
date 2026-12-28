#[macro_use]
extern crate log;

#[macro_use]
extern crate async_trait;

use std::collections::HashMap;

use librespot_protocol::{
    extended_metadata::{BatchedEntityRequest, EntityRequest, ExtensionQuery},
    extension_kind::ExtensionKind,
};
use protobuf::{EnumOrUnknown, Message};

use librespot_core::{Error, Session, SpotifyUri};

pub mod album;
pub mod artist;
pub mod audio;
pub mod availability;
pub mod content_rating;
pub mod copyright;
pub mod episode;
pub mod error;
pub mod external_id;
pub mod image;
pub mod lyrics;
pub mod playlist;
mod request;
pub mod restriction;
pub mod sale_period;
pub mod show;
pub mod track;
mod util;
pub mod video;

pub use error::MetadataError;
use request::RequestResult;

pub use album::Album;
pub use artist::Artist;
pub use episode::Episode;
pub use lyrics::Lyrics;
pub use playlist::Playlist;
pub use show::Show;
pub use track::Track;

#[async_trait]
pub trait Metadata: Send + Sized + 'static {
    type Message: protobuf::Message + std::fmt::Debug;

    // Request a protobuf
    async fn request(session: &Session, id: &SpotifyUri) -> RequestResult;

    // Request a metadata struct
    async fn get(session: &Session, id: &SpotifyUri) -> Result<Self, Error> {
        let response = Self::request(session, id).await?;
        Self::from_bytes(&response, id)
    }

    // Read the answer to a request
    fn from_bytes(data: &[u8], id: &SpotifyUri) -> Result<Self, Error> {
        let msg = Self::Message::parse_from_bytes(data)?;
        trace!("Received metadata: {msg:#?}");
        Self::parse(&msg, id)
    }

    fn parse(msg: &Self::Message, _: &SpotifyUri) -> Result<Self, Error>;
}

/// Requests the metadata of many items at once and returns it by URI. Items
/// without an answer are missing.
pub async fn request_batch(
    session: &Session,
    uris: &[SpotifyUri],
) -> Result<HashMap<String, Vec<u8>>, Error> {
    let entity = |uri: &SpotifyUri| {
        let kind = match uri {
            SpotifyUri::Track { .. } => ExtensionKind::TRACK_V4,
            SpotifyUri::Episode { .. } => ExtensionKind::EPISODE_V4,
            SpotifyUri::Album { .. } => ExtensionKind::ALBUM_V4,
            SpotifyUri::Artist { .. } => ExtensionKind::ARTIST_V4,
            SpotifyUri::Show { .. } => ExtensionKind::SHOW_V4,
            _ => return None,
        };
        Some(EntityRequest {
            entity_uri: uri.to_uri(),
            query: vec![ExtensionQuery {
                extension_kind: EnumOrUnknown::new(kind),
                ..Default::default()
            }],
            ..Default::default()
        })
    };
    let request = BatchedEntityRequest {
        entity_request: uris.iter().filter_map(entity).collect(),
        ..Default::default()
    };
    if request.entity_request.is_empty() {
        return Ok(HashMap::new());
    }
    let answer = session.spclient().get_extended_metadata(request).await?;
    Ok(answer
        .extended_metadata
        .into_iter()
        .flat_map(|array| array.extension_data)
        .filter_map(|mut item| Some((item.entity_uri, item.extension_data.take()?.value)))
        .collect())
}
