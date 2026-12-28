//! Who may see a playlist and who may change it.

use http::Method;
use librespot_protocol::playlist4_external::{
    op, Item, ItemAttributes, ItemAttributesPartialState, Op, SelectedListContent,
    UpdateItemAttributes,
};
use protobuf::Message;
use serde_json::{json, Value};

use crate::client::Client;
use crate::error::{Error, Result};
use crate::web::{id_in, is_token, text};

/// How long somebody can accept an invitation.
const WEEK_MS: u64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Access {
    /// Only for the owner and those who were invited.
    Private,
    /// Everybody with the link can listen.
    #[default]
    Listen,
    /// Everybody with the link can also change it.
    Change,
}

impl Access {
    fn level(self) -> &'static str {
        match self {
            Self::Private => "BLOCKED",
            Self::Listen => "VIEWER",
            Self::Change => "CONTRIBUTOR",
        }
    }

    fn read(answer: &Value) -> Option<Self> {
        let level = text(answer, "permission_level");
        let all = [Self::Private, Self::Listen, Self::Change];
        all.into_iter().find(|access| access.level() == level)
    }
}

fn path(id: &str, rest: &str) -> String {
    format!("/playlist-permission/v1/playlist/{id}/permission{rest}")
}

/// The playlist and the token in an invitation.
fn invitation(link: &str) -> Option<(String, String)> {
    let (_, rest) = link.trim().split_once("/playlist/")?;
    let (id, query) = rest.split_once('?')?;
    let mut parts = query.split(['&', '#']);
    let token = parts.find_map(|part| part.strip_prefix("pt="))?;
    (is_token(id) && is_token(token)).then(|| (id.into(), token.into()))
}

/// Whether [`Client::accept_invitation`] knows what to do with a link.
pub fn is_invitation(link: &str) -> bool {
    invitation(link).is_some()
}

impl Client {
    /// Who can do what with a playlist.
    pub async fn access(&self, uri: &str) -> Result<Access> {
        let path = path(id_in(uri, "playlist")?, "/base");
        let answer = self.json(Method::GET, &path, None).await?;
        Access::read(&answer).ok_or_else(|| Error::Other("Spotify does not say who may".into()))
    }

    pub async fn set_access(&self, uri: &str, access: Access) -> Result<()> {
        let path = path(id_in(uri, "playlist")?, "/base");
        // It says which version it is, and the change has to fit to that.
        let mut state = self.json(Method::GET, &path, None).await?;
        let name = match state.get("permission_level") {
            Some(_) => "permission_level",
            None => "permissionLevel",
        };
        if !state.is_object() {
            state = json!({});
        }
        state[name] = access.level().into();
        self.json(Method::POST, &path, Some(state)).await?;
        Ok(())
    }

    /// A link with which others can change a playlist, valid for a week.
    pub async fn invite(&self, uri: &str) -> Result<String> {
        let id = id_in(uri, "playlist")?;
        let body = json!({
            "permission": { "permissionLevel": Access::Change.level() },
            "ttlMs": WEEK_MS,
        });
        let answer = self
            .json(Method::POST, &path(id, "-grant"), Some(body))
            .await?;
        let token = text(&answer, "token");
        match is_token(&token) {
            true => Ok(format!("https://open.spotify.com/playlist/{id}?pt={token}")),
            false => Err(Error::Other("Spotify sent no invitation".into())),
        }
    }

    /// Returns the address of the playlist.
    pub async fn accept_invitation(&self, link: &str) -> Result<String> {
        let (id, token) = invitation(link)
            .ok_or_else(|| Error::Unsupported("This is not an invitation to a playlist".into()))?;
        let path = path(&id, &format!("-grant/token/{token}/claim"));
        self.json(Method::POST, &path, None).await?;
        Ok(format!("spotify:playlist:{id}"))
    }

    /// Shows a playlist on the profile of the user, or no longer.
    pub async fn set_on_profile(&self, uri: &str, public: bool) -> Result<()> {
        id_in(uri, "playlist")?;
        let spclient = self.session.spclient();
        let lists = spclient.get_rootlist(0, Some(1)).await?;
        let lists =
            SelectedListContent::parse_from_bytes(&lists).map_err(librespot_core::Error::from)?;
        let op = Op {
            kind: Some(op::Kind::UPDATE_ITEM_ATTRIBUTES.into()),
            update_item_attributes: Some(publish(uri, public)).into(),
            ..Default::default()
        };
        self.change_lists(lists.revision, vec![op]).await
    }
}

fn publish(uri: &str, public: bool) -> UpdateItemAttributes {
    let values = ItemAttributes {
        public: Some(public),
        ..Default::default()
    };
    UpdateItemAttributes {
        new_attributes: Some(ItemAttributesPartialState {
            values: Some(values).into(),
            ..Default::default()
        })
        .into(),
        item: Some(Item {
            uri: Some(uri.to_string()),
            ..Default::default()
        })
        .into(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_levels() {
        for access in [Access::Private, Access::Listen, Access::Change] {
            let answer = json!({ "permissionLevel": access.level() });
            assert_eq!(Access::read(&answer), Some(access));
        }
        assert_eq!(Access::read(&json!({})), None);
    }

    #[test]
    fn reads_invitations() {
        let link = "https://open.spotify.com/playlist/ab1?si=x&pt=t0k";
        assert_eq!(invitation(link), Some(("ab1".into(), "t0k".into())));
        for bad in [
            "https://open.spotify.com/playlist/ab1?si=x",
            "https://open.spotify.com/playlist/ab1",
            "https://open.spotify.com/playlist/ab1?pt=../x",
            "https://open.spotify.com/album/ab1?pt=t0k",
        ] {
            assert!(!is_invitation(bad), "{bad}");
        }
    }

    #[test]
    fn publishes_a_playlist() {
        let change = publish("spotify:playlist:1", true);
        assert_eq!(change.item.uri(), "spotify:playlist:1");
        assert!(change.new_attributes.values.public());
        // All that has to be there is there.
        assert!(change.write_to_bytes().is_ok());
    }
}
