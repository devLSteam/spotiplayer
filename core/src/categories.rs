//! The categories to browse: music, podcasts, moods and more.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::browse::{Entry, Kind};
use crate::client::Client;
use crate::error::Result;
use crate::web::{list, picture, text, BROWSE_ALL, BROWSE_PAGE};

const WEB_PLAYER: &str = "INTEGRATION_WEB_PLAYER";

/// A tile that leads to a [`Category`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tile {
    pub uri: String,
    pub title: String,
    /// Red, green and blue.
    pub color: [u8; 3],
    pub cover_url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Category {
    pub title: String,
    pub color: Option<[u8; 3]>,
    /// More categories within this one.
    pub tiles: Vec<Tile>,
    pub shelves: Vec<(String, Vec<Entry>)>,
}

/// Whether [`Client::category`] knows what is behind it.
pub fn is_category(uri: &str) -> bool {
    uri.starts_with("spotify:page:") || uri.starts_with("spotify:genre:")
}

fn color(value: &Value) -> Option<[u8; 3]> {
    let hex = value["hex"].as_str()?.strip_prefix('#')?;
    let number = u32::from_str_radix(hex.get(..6)?, 16).ok()?;
    let [_, red, green, blue] = number.to_be_bytes();
    Some([red, green, blue])
}

/// The largest picture that is not larger than needed.
fn cover(images: &Value) -> Option<String> {
    let sources = list(images, "sources");
    let width = |source: &&Value| source["width"].as_u64().unwrap_or(300);
    let fits = sources.iter().filter(|s| width(s) <= 320).max_by_key(width);
    let source = fits.or_else(|| sources.iter().min_by_key(width))?;
    picture(source["url"].as_str()?)
}

fn title(value: &Value) -> String {
    text(&value["title"], "transformedLabel")
}

fn tile(uri: &str, data: &Value) -> Option<Tile> {
    let card = &data["data"]["cardRepresentation"];
    let tile = Tile {
        uri: uri.to_string(),
        title: title(card),
        color: color(&card["backgroundColor"]).unwrap_or([0x53, 0x53, 0x53]),
        cover_url: cover(&card["artwork"]),
    };
    (is_category(uri) && !tile.title.is_empty()).then_some(tile)
}

fn names(value: &Value) -> String {
    let name = |item: &Value| match text(&item["profile"], "name") {
        name if name.is_empty() => text(item, "name"),
        name => name,
    };
    let names: Vec<String> = value.as_array().into_iter().flatten().map(name).collect();
    names.join(", ")
}

fn entry(data: &Value) -> Option<Entry> {
    let name = || text(data, "name");
    let (kind, title, subtitle, cover_url) = match data["__typename"].as_str()? {
        "Playlist" => {
            let owner = text(&data["ownerV2"]["data"], "name");
            let images = &data["images"]["items"][0];
            (Kind::Playlist, name(), owner, cover(images))
        }
        "Album" => {
            let artists = names(&data["artists"]["items"]);
            (Kind::Album, name(), artists, cover(&data["coverArt"]))
        }
        "Artist" => {
            let name = text(&data["profile"], "name");
            let image = cover(&data["visuals"]["avatarImage"]);
            (Kind::Artist, name, String::new(), image)
        }
        "Podcast" => {
            let by = text(&data["publisher"], "name");
            (Kind::Podcast, name(), by, cover(&data["coverArt"]))
        }
        "Audiobook" => {
            let by = names(&data["authorsV2"]);
            (Kind::Audiobook, name(), by, cover(&data["coverArt"]))
        }
        _ => return None,
    };
    let uri = text(data, "uri");
    (Kind::of(&uri).is_some() && !title.is_empty()).then_some(Entry {
        uri,
        kind,
        title,
        subtitle,
        cover_url,
        added_at: 0,
    })
}

fn sections(value: &Value) -> impl Iterator<Item = &Value> {
    list(&value["sections"], "items").iter()
}

fn items(section: &Value) -> impl Iterator<Item = (&str, &Value)> {
    let items = list(&section["sectionItems"], "items").iter();
    items.filter_map(|item| Some((item["uri"].as_str()?, &item["content"]["data"])))
}

fn tiles(value: &Value) -> Vec<Tile> {
    let all = sections(value).flat_map(items);
    all.filter_map(|(uri, data)| tile(uri, data)).collect()
}

fn read(browse: &Value) -> Category {
    let mut shelves = Vec::new();
    for section in sections(browse) {
        let entries: Vec<Entry> = items(section).filter_map(|(_, data)| entry(data)).collect();
        if !entries.is_empty() {
            shelves.push((title(&section["data"]), entries));
        }
    }
    let header = &browse["header"];
    Category {
        title: title(header),
        color: color(&header["backgroundColor"]).or_else(|| color(&header["color"])),
        tiles: tiles(browse),
        shelves,
    }
}

impl Client {
    /// All that can be browsed.
    pub async fn categories(&self) -> Result<Vec<Tile>> {
        let variables = json!({
            "pagePagination": { "offset": 0, "limit": 10 },
            "sectionPagination": { "offset": 0, "limit": 99 },
            "browseEndUserIntegration": WEB_PLAYER,
        });
        let data = self.query(&BROWSE_ALL, variables).await?;
        Ok(tiles(&data["browseStart"]))
    }

    pub async fn category(&self, uri: &str) -> Result<Category> {
        let variables = json!({
            "pagePagination": { "offset": 0, "limit": 20 },
            "sectionPagination": { "offset": 0, "limit": 20 },
            "uri": uri,
            "browseEndUserIntegration": WEB_PLAYER,
            "includeEpisodeContentRatingsV2": false,
        });
        let data = self.query(&BROWSE_PAGE, variables).await?;
        Ok(read(&data["browse"]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(text: &str) -> Value {
        json!({ "transformedLabel": text })
    }

    #[test]
    fn reads_tiles() {
        let card = |uri: &str, title: &str| {
            json!({ "uri": uri, "content": { "data": {
                "__typename": "BrowseSectionContainer",
                "data": { "cardRepresentation": {
                    "title": label(title),
                    "backgroundColor": { "hex": "#E8115B" },
                    "artwork": { "sources": [{ "url": "https://i.scdn.co/image/a" }] },
                }},
            }}})
        };
        let answer = json!({ "sections": { "items": [{ "sectionItems": { "items": [
            card("spotify:page:a", "Pop"),
            card("spotify:page:b", ""),
            card("https://example.org", "Elsewhere"),
            { "uri": "spotify:page:c", "content": null },
        ]}}]}});
        let tiles = tiles(&answer);
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].color, [0xe8, 0x11, 0x5b]);
        assert_eq!(
            tiles[0].cover_url.as_deref(),
            Some("https://i.scdn.co/image/a")
        );
    }

    #[test]
    fn reads_a_category() {
        let image = |width: u32| json!({ "url": format!("https://x/{width}"), "width": width });
        let data = json!([
            { "__typename": "Playlist", "uri": "spotify:playlist:1", "name": "Hits",
              "ownerV2": { "data": { "name": "Spotify" } },
              "images": { "items": [{ "sources": [image(640), image(300), image(64)] }] } },
            { "__typename": "Artist", "uri": "spotify:artist:1", "profile": { "name": "Ida" } },
            { "__typename": "Audiobook", "uri": "spotify:show:1", "name": "A Book",
              "authorsV2": [{ "name": "Mara" }, { "name": "Ida" }] },
            { "__typename": "Merch", "uri": "spotify:merch:1", "name": "Shirt" },
        ]);
        let items = data.as_array().unwrap().iter();
        let items: Vec<Value> = items
            .map(|data| json!({ "uri": data["uri"], "content": { "data": data } }))
            .collect();
        let category = read(&json!({
            "header": { "title": label("Pop"), "backgroundColor": { "hex": "#010203" } },
            "sections": { "items": [
                { "data": { "title": label("Popular") }, "sectionItems": { "items": items } },
                { "data": {}, "sectionItems": { "items": [] } },
            ]},
        }));
        assert_eq!(
            (category.title.as_str(), category.color),
            ("Pop", Some([1, 2, 3]))
        );
        assert_eq!(category.shelves.len(), 1);
        let (title, entries) = &category.shelves[0];
        assert_eq!((title.as_str(), entries.len()), ("Popular", 3));
        assert_eq!(entries[0].cover_url.as_deref(), Some("https://x/300"));
        assert_eq!(entries[2].subtitle, "Mara, Ida");
        assert_eq!(read(&Value::Null), Category::default());
    }
}
