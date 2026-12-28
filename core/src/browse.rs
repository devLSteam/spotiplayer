//! What Spotify's own apps offer besides single links: search, artists, the
//! library of the account and changes to it.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use librespot_core::spclient::RequestOptions;
use librespot_core::{SpotifyId, SpotifyUri};
use librespot_metadata::image::Images;
use librespot_metadata::{request_batch, Album, Artist, Metadata, Show};
use librespot_protocol::collection2v2::CollectionItem;
use librespot_protocol::playlist4_external::{
    op, Add, ChangeInfo, CreateListReply, Delta, Item, ListAttributes, ListAttributesPartialState,
    ListChanges, ListUpdateRequest, Op, RegisterPlaylistImageRequest,
    RegisterPlaylistImageResponse, Rem, SelectedListContent, UpdateListAttributes,
};
use protobuf::{EnumOrUnknown, Message};
use serde::{Deserialize, Serialize};

use crate::client::{Client, Details, Job, BATCH, MAX_PAGES, PAGE};
use crate::folders::{self, FolderEdit, Folders};
use crate::lyrics::{self, Line};
use crate::people::Person;
use crate::web::picture;
use crate::{Error, Result};

/// Between two requests that belong together.
const PAUSE: Duration = Duration::from_millis(250);
/// Playlists per page of the library.
const LISTS: usize = 200;
/// Covers of artists are an extra request, so only for the best hits.
const MAX_ARTISTS: usize = 8;
const MAX_RELATED: usize = 12;
/// Podcasts to look into for new episodes, and how many of each.
const MAX_SHOWS: usize = 12;
const PER_SHOW: usize = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    #[default]
    Playlist,
    Album,
    Artist,
    Podcast,
    Episode,
    Track,
    /// With playlists of the user in it.
    Folder,
    /// Has the address of a podcast, only its data tells.
    Audiobook,
    /// Another user.
    Profile,
    /// See [`Client::category`].
    Category,
}

impl Kind {
    /// As in [`Collection::kind`](crate::Collection::kind).
    pub fn name(self) -> &'static str {
        match self {
            Self::Playlist => "Playlist",
            Self::Album => "Album",
            Self::Artist => "Artist",
            Self::Podcast => "Podcast",
            Self::Episode => "Episode",
            Self::Track => "Track",
            Self::Folder => "Folder",
            Self::Audiobook => "Audiobook",
            Self::Profile => "Profile",
            Self::Category => "Category",
        }
    }

    pub fn of(uri: &str) -> Option<Self> {
        let mut parts = uri.split(':').skip(1);
        Some(match parts.next()? {
            "playlist" => Self::Playlist,
            "album" => Self::Album,
            "artist" => Self::Artist,
            "show" => Self::Podcast,
            "episode" => Self::Episode,
            "track" => Self::Track,
            "folder" => Self::Folder,
            "user" if uri.split(':').count() == 3 => Self::Profile,
            "page" | "genre" => Self::Category,
            // "spotify:collection:tracks", the Liked Songs.
            "collection" => Self::Playlist,
            _ => return None,
        })
    }
}

/// Something to open or play, with just enough to show it in a list.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub uri: String,
    pub kind: Kind,
    pub title: String,
    /// The artist, the owner or the publisher.
    pub subtitle: String,
    pub cover_url: Option<String>,
    /// Seconds since 1970; 0 is unknown.
    #[serde(default)]
    pub added_at: i64,
}

/// An artist or album a track belongs to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub uri: String,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct Found {
    pub tracks: Vec<(Job, Details)>,
    pub artists: Vec<Entry>,
    pub albums: Vec<Entry>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ArtistPage {
    pub uri: String,
    pub name: String,
    pub cover_url: Option<String>,
    pub about: String,
    pub popular: Vec<Job>,
    pub albums: Vec<Entry>,
    pub singles: Vec<Entry>,
    pub related: Vec<Entry>,
}

/// What the user saved in their account.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Library {
    pub user: String,
    /// As shown to others.
    pub name: String,
    pub entries: Vec<Entry>,
    /// Addresses of the Liked Songs.
    pub liked: HashSet<String>,
    #[serde(default)]
    pub folders: Folders,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewEpisode {
    pub show: String,
    pub job: Job,
    pub details: Details,
}

/// One change to the songs of a playlist. Rows count from 0.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Add(Vec<String>),
    /// The row and what the user sees there.
    Remove(usize, String),
    Move {
        from: usize,
        to: usize,
        uri: String,
    },
    Rename(String),
    /// Leaves only the first of songs that are there more than once.
    Tidy,
    /// A picture that Spotify has, by its id.
    Picture(Vec<u8>),
}

fn job(uri: SpotifyUri) -> Job {
    Job {
        uri,
        subdir: None,
        numbered: false,
        cover_url: None,
    }
}

/// The set of the account that holds things like this one.
fn set_for(uri: &str) -> Result<&'static str> {
    match Kind::of(uri) {
        Some(Kind::Track | Kind::Album) => Ok("collection"),
        Some(Kind::Artist) => Ok("artist"),
        Some(Kind::Podcast) => Ok("show"),
        _ => Err(Error::Unsupported(format!("cannot save {uri}"))),
    }
}

pub(crate) fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs() as i64)
}

/// Spotify wants the words of a search joined by plus signs.
fn search_uri(query: &str) -> String {
    let words: Vec<_> = query.split_whitespace().map(urlencoding::encode).collect();
    format!("spotify:search:{}", words.join("+"))
}

/// The artists and albums of the tracks that were found, best first: those
/// whose name fits the query, then those with the most tracks.
fn derive(query: &str, tracks: &[(Job, Details)]) -> (Vec<Entry>, Vec<Entry>) {
    let query = query.trim().to_lowercase();
    let mut artists: Vec<(Entry, usize)> = Vec::new();
    let mut albums: Vec<(Entry, usize)> = Vec::new();
    let count = |list: &mut Vec<(Entry, usize)>, entry: Entry| match list
        .iter_mut()
        .find(|(known, _)| known.uri == entry.uri)
    {
        Some((_, count)) => *count += 1,
        None => list.push((entry, 1)),
    };
    for (_, details) in tracks {
        for artist in &details.artists {
            let entry = Entry {
                uri: artist.uri.clone(),
                kind: Kind::Artist,
                title: artist.name.clone(),
                ..Default::default()
            };
            count(&mut artists, entry);
        }
        if let Some(album) = &details.album {
            let entry = Entry {
                uri: album.uri.clone(),
                kind: Kind::Album,
                title: album.name.clone(),
                subtitle: match details.known.album_artist.as_str() {
                    "" => details.known.artist.clone(),
                    artist => artist.to_string(),
                },
                cover_url: details.cover_url.clone(),
                ..Default::default()
            };
            count(&mut albums, entry);
        }
    }
    let sorted = |mut list: Vec<(Entry, usize)>| {
        list.sort_by_key(|(entry, count)| {
            let name = entry.title.to_lowercase();
            let fit = match () {
                () if name == query => 0,
                () if name.starts_with(&query) => 1,
                () if name.contains(&query) => 2,
                () => 3,
            };
            (fit, std::cmp::Reverse(*count))
        });
        list.into_iter().map(|(entry, _)| entry).collect()
    };
    (sorted(artists), sorted(albums))
}

pub(crate) fn add_op(index: Option<usize>, items: Vec<Item>) -> Op {
    Op {
        kind: Some(EnumOrUnknown::new(op::Kind::ADD)),
        add: Some(Add {
            from_index: index.map(|index| index as i32),
            add_last: index.is_none().then_some(true),
            items,
            ..Default::default()
        })
        .into(),
        ..Default::default()
    }
}

pub(crate) fn remove_op(index: usize, item: Item) -> Op {
    Op {
        kind: Some(EnumOrUnknown::new(op::Kind::REM)),
        rem: Some(Rem {
            from_index: Some(index as i32),
            length: Some(1),
            items: vec![item],
            ..Default::default()
        })
        .into(),
        ..Default::default()
    }
}

pub(crate) fn item(uri: &str) -> Item {
    Item {
        uri: Some(uri.to_string()),
        ..Default::default()
    }
}

/// The row that holds `uri` and is closest to where the user saw it, as the
/// list may have changed elsewhere in the meantime.
fn locate(items: &[Item], row: usize, uri: &str) -> Result<usize> {
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.uri() == uri)
        .map(|(index, _)| index)
        .min_by_key(|index| index.abs_diff(row))
        .ok_or_else(|| Error::Other("This song is no longer in the playlist".into()))
}

/// What Spotify has to do for `edit` with a list that holds `items` now.
fn ops(items: &[Item], edit: &Edit) -> Result<Vec<Op>> {
    Ok(match edit {
        Edit::Add(uris) => vec![add_op(None, uris.iter().map(|uri| item(uri)).collect())],
        Edit::Remove(row, uri) => {
            let row = locate(items, *row, uri)?;
            vec![remove_op(row, items[row].clone())]
        }
        // Taking it out and putting it back is clear about where it goes.
        Edit::Move { from, to, uri } => {
            let from = locate(items, *from, uri)?;
            let to = (*to).min(items.len() - 1);
            if from == to {
                return Ok(Vec::new());
            }
            let item = items[from].clone();
            vec![remove_op(from, item.clone()), add_op(Some(to), vec![item])]
        }
        // From the end, so the places of the others stay right.
        Edit::Tidy => {
            let mut seen = HashSet::new();
            let doubles = items.iter().enumerate();
            let doubles: Vec<_> = doubles.filter(|(_, i)| !seen.insert(i.uri())).collect();
            let doubles = doubles.into_iter().rev();
            doubles
                .map(|(row, item)| remove_op(row, item.clone()))
                .collect()
        }
        Edit::Rename(name) => vec![attributes_op(ListAttributes {
            name: Some(name.clone()),
            ..Default::default()
        })],
        Edit::Picture(picture) => vec![attributes_op(ListAttributes {
            picture: Some(picture.clone()),
            ..Default::default()
        })],
    })
}

fn attributes_op(values: ListAttributes) -> Op {
    Op {
        kind: Some(EnumOrUnknown::new(op::Kind::UPDATE_LIST_ATTRIBUTES)),
        update_list_attributes: Some(UpdateListAttributes {
            new_attributes: Some(ListAttributesPartialState {
                values: Some(values).into(),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        })
        .into(),
        ..Default::default()
    }
}

/// The address of the first playlist in an answer about a radio.
fn radio_uri(json: &[u8]) -> Option<String> {
    let answer: serde_json::Value = serde_json::from_slice(json).ok()?;
    let items = answer["mediaItems"].as_array()?;
    let uri = items.iter().find_map(|item| item["uri"].as_str())?;
    Some(uri.to_string())
}

/// Takes pictures and answers with a token for them.
const UPLOAD_URL: &str = "https://image-upload.spotify.com/v4/playlist";

fn playlist_id(uri: &str) -> Result<SpotifyId> {
    match SpotifyUri::from_uri(uri)? {
        SpotifyUri::Playlist { id, .. } => Ok(id),
        _ => Err(Error::Unsupported(format!("{uri} is no playlist"))),
    }
}

impl Client {
    /// Spotify only finds tracks for this app, so artists and albums are
    /// those of the tracks.
    pub async fn search(&self, query: &str) -> Result<Found> {
        self.check_account()?;
        let context = self
            .session
            .spclient()
            .get_context(&search_uri(query))
            .await?;
        let mut seen = HashSet::new();
        let jobs: Vec<Job> = context
            .pages
            .iter()
            .flat_map(|page| &page.tracks)
            .filter(|track| seen.insert(track.uri().to_string()))
            .filter_map(|track| SpotifyUri::from_uri(track.uri()).ok())
            .filter(|uri| matches!(uri, SpotifyUri::Track { .. } | SpotifyUri::Episode { .. }))
            .take(BATCH)
            .map(job)
            .collect();
        if jobs.is_empty() {
            return Ok(Found::default());
        }
        let details = self.details(&jobs).await?;
        let tracks: Vec<_> = jobs
            .into_iter()
            .zip(details)
            .filter_map(|(job, details)| Some((job, details?)))
            .collect();
        let (mut artists, albums) = derive(query, &tracks);
        artists.truncate(MAX_ARTISTS);
        if let Err(e) = self.add_portraits(&mut artists).await {
            log::debug!("no pictures of the artists: {e}");
        }
        Ok(Found {
            tracks,
            artists,
            albums,
        })
    }

    async fn add_portraits(&self, artists: &mut [Entry]) -> Result<()> {
        let uris: Vec<&str> = artists.iter().map(|a| a.uri.as_str()).collect();
        let known = self.entries(&uris).await?;
        for artist in artists {
            if let Some(entry) = known.get(&artist.uri) {
                artist.cover_url.clone_from(&entry.cover_url);
            }
        }
        Ok(())
    }

    fn entry(&self, uri: &SpotifyUri, data: &[u8]) -> Result<Entry> {
        let (kind, title, subtitle, images): (_, _, _, Images) = match uri {
            SpotifyUri::Album { .. } => {
                let album = Album::from_bytes(data, uri)?;
                let artists: Vec<&str> = album.artists.iter().map(|a| a.name.as_str()).collect();
                (Kind::Album, album.name, artists.join(", "), album.covers)
            }
            SpotifyUri::Artist { .. } => {
                let artist = Artist::from_bytes(data, uri)?;
                let portraits = if artist.portraits.is_empty() {
                    artist.portrait_group
                } else {
                    artist.portraits
                };
                (Kind::Artist, artist.name, String::new(), portraits)
            }
            SpotifyUri::Show { .. } => {
                let show = Show::from_bytes(data, uri)?;
                let kind = match show.is_audiobook {
                    true => Kind::Audiobook,
                    false => Kind::Podcast,
                };
                (kind, show.name, show.publisher, show.covers)
            }
            other => {
                return Err(Error::Unsupported(format!(
                    "no entry for {}",
                    other.to_uri()
                )))
            }
        };
        Ok(Entry {
            uri: uri.to_uri(),
            kind,
            title,
            subtitle,
            cover_url: self.largest_image(&images),
            added_at: 0,
        })
    }

    /// Names and covers of albums, artists and podcasts by address.
    pub async fn entries(&self, uris: &[&str]) -> Result<HashMap<String, Entry>> {
        let uris: Vec<SpotifyUri> = uris
            .iter()
            .filter_map(|uri| SpotifyUri::from_uri(uri).ok())
            .collect();
        let mut found = HashMap::new();
        for (index, batch) in uris.chunks(BATCH).enumerate() {
            if index > 0 {
                tokio::time::sleep(PAUSE).await;
            }
            let answers = request_batch(&self.session, batch).await?;
            for uri in batch {
                let address = uri.to_uri();
                let Some(data) = answers.get(&address) else {
                    continue;
                };
                match self.entry(uri, data) {
                    Ok(entry) => {
                        found.insert(address, entry);
                    }
                    Err(e) => log::debug!("cannot read {address}: {e}"),
                }
            }
        }
        Ok(found)
    }

    /// As [`Self::entries`], but in the given order.
    async fn in_order(&self, uris: &[String]) -> Result<Vec<Entry>> {
        let uris: Vec<&str> = uris.iter().map(String::as_str).collect();
        let mut found = self.entries(&uris).await?;
        Ok(uris.iter().filter_map(|uri| found.remove(*uri)).collect())
    }

    /// The name, the picture and the text of an artist.
    pub async fn about(&self, uri: &str) -> Result<ArtistPage> {
        let uri = SpotifyUri::from_uri(uri)?;
        let artist = Artist::get(&self.session, &uri).await?;
        Ok(self.portrait(&uri, &artist))
    }

    fn portrait(&self, uri: &SpotifyUri, artist: &Artist) -> ArtistPage {
        let about = artist.biographies.first();
        ArtistPage {
            uri: uri.to_uri(),
            name: artist.name.clone(),
            cover_url: self
                .largest_image(&artist.portraits)
                .or_else(|| self.largest_image(&artist.portrait_group)),
            about: about.map(|b| plain(&b.text)).unwrap_or_default(),
            ..Default::default()
        }
    }

    pub async fn artist(&self, uri: &str) -> Result<ArtistPage> {
        let uri = SpotifyUri::from_uri(uri)?;
        let artist = Artist::get(&self.session, &uri).await?;
        let popular = artist.top_tracks.for_country(&self.session.country());
        let addresses = |uris: Vec<&SpotifyUri>| -> Vec<String> {
            uris.into_iter().take(BATCH).map(|u| u.to_uri()).collect()
        };
        let albums = addresses(artist.albums_current().collect());
        let singles = addresses(artist.singles_current().collect());
        let related = artist.related.iter().take(MAX_RELATED);
        let related: Vec<String> = related.map(|artist| artist.id.to_uri()).collect();
        Ok(ArtistPage {
            popular: popular.iter().take(10).cloned().map(job).collect(),
            albums: self.in_order(&albums).await?,
            singles: self.in_order(&singles).await?,
            // Not worth failing for.
            related: self.in_order(&related).await.unwrap_or_default(),
            ..self.portrait(&uri, &artist)
        })
    }

    /// The name others see, for an account name.
    pub async fn display_name(&self, user: &str) -> Result<String> {
        Ok(self.look_up(user).await?.name)
    }

    pub(crate) async fn look_up(&self, user: &str) -> Result<Person> {
        let name = urlencoding::encode(user);
        let request = self
            .session
            .spclient()
            .get_user_profile(&name, Some(0), Some(0));
        let answer: serde_json::Value =
            serde_json::from_slice(&request.await?).map_err(|e| Error::Other(e.to_string()))?;
        Ok(Person {
            name: answer["name"].as_str().unwrap_or(user).to_string(),
            cover_url: picture(answer["image_url"].as_str().unwrap_or_default()),
        })
    }

    pub fn user(&self) -> String {
        self.session.username()
    }

    /// Everything the user saved. What is in `known` is not asked for again.
    pub async fn library(&self, known: &Library) -> Result<Library> {
        self.check_account()?;
        let user = self.user();
        let name = match known.name.as_str() {
            name if !name.is_empty() && known.user == user => name.to_string(),
            _ => self.display_name(&user).await.unwrap_or_default(),
        };
        let (mut entries, folders) = self.playlists(&user, &name).await?;
        let mut liked = HashSet::new();
        let mut saved: Vec<(String, i64)> = Vec::new();
        for set in ["collection", "artist", "show"] {
            tokio::time::sleep(PAUSE).await;
            for item in self.collection(set).await? {
                if item.uri.starts_with("spotify:track:") {
                    liked.insert(item.uri);
                } else {
                    saved.push((item.uri, item.added_at));
                }
            }
        }
        let known: HashMap<&str, &Entry> =
            known.entries.iter().map(|e| (e.uri.as_str(), e)).collect();
        let unknown: Vec<&str> = saved
            .iter()
            .map(|(uri, _)| uri.as_str())
            .filter(|uri| !known.contains_key(uri))
            .collect();
        let new = self.entries(&unknown).await?;
        entries.extend(saved.iter().filter_map(|(uri, added_at)| {
            let entry = new.get(uri).or_else(|| known.get(uri.as_str()).copied())?;
            Some(Entry {
                added_at: *added_at,
                ..entry.clone()
            })
        }));
        Ok(Library {
            user,
            name,
            entries,
            liked,
            folders,
        })
    }

    async fn playlists(&self, user: &str, name: &str) -> Result<(Vec<Entry>, Folders)> {
        let (mut entries, mut all) = (Vec::new(), Vec::new());
        for page in 0..MAX_PAGES {
            let from = page * LISTS;
            let request = self.session.spclient().get_rootlist(from, Some(LISTS));
            let list = SelectedListContent::parse_from_bytes(&request.await?)
                .map_err(librespot_core::Error::from)?;
            let count = list.contents.items.len();
            all.extend(
                list.contents
                    .items
                    .iter()
                    .map(|item| item.uri().to_string()),
            );
            // Folders are marked by entries of their own.
            for (item, meta) in list.contents.items.iter().zip(&list.contents.meta_items) {
                if Kind::of(item.uri()) != Some(Kind::Playlist) || meta.attributes.name().is_empty()
                {
                    continue;
                }
                let attributes = &meta.attributes;
                let owner = meta.owner_username();
                entries.push(Entry {
                    uri: item.uri().to_string(),
                    kind: Kind::Playlist,
                    title: attributes.name().to_string(),
                    subtitle: match owner {
                        owner if owner == user => name.to_string(),
                        "spotify" => "Spotify".to_string(),
                        _ => String::new(),
                    },
                    cover_url: self.playlist_cover(attributes),
                    added_at: item.attributes.timestamp() / 1000,
                });
            }
            if count == 0 || from + count >= list.length() as usize {
                break;
            }
            tokio::time::sleep(PAUSE).await;
        }
        Ok((entries, Folders::read(all.iter().map(String::as_str))))
    }

    pub(crate) fn playlist_cover(&self, attributes: &ListAttributes) -> Option<String> {
        let mut sizes = attributes.picture_size.iter();
        sizes
            .rfind(|size| !size.url().is_empty())
            .map(|size| size.url().to_string())
            .or_else(|| {
                let picture = attributes.picture();
                (picture.len() == 20)
                    .then(|| self.image_url(&librespot_core::FileId::from(picture)))
            })
    }

    /// All items of one of the sets of the account.
    pub(crate) async fn collection(&self, set: &str) -> Result<Vec<CollectionItem>> {
        let mut items = Vec::new();
        let mut token = String::new();
        for _ in 0..MAX_PAGES {
            let spclient = self.session.spclient();
            let page = spclient.get_collection_page(set, &token, PAGE).await?;
            items.extend(page.items.into_iter().filter(|item| !item.is_removed));
            if page.next_page_token.is_empty() || page.next_page_token == token {
                break;
            }
            token = page.next_page_token;
        }
        Ok(items)
    }

    /// Adds a track, album, artist or podcast to the account, or removes it.
    /// Playlists of others go into the list of playlists.
    pub async fn set_saved(&self, uri: &str, saved: bool) -> Result<()> {
        if Kind::of(uri) == Some(Kind::Playlist) {
            return self.list_playlist(uri, saved).await;
        }
        let item = CollectionItem {
            uri: uri.to_string(),
            added_at: now(),
            is_removed: !saved,
            ..Default::default()
        };
        let set = set_for(uri)?;
        self.session
            .spclient()
            .write_collection(set, vec![item])
            .await?;
        Ok(())
    }

    fn changes(&self, revision: Option<Vec<u8>>, ops: Vec<Op>) -> ListChanges {
        let info = ChangeInfo {
            user: Some(self.user()),
            timestamp: Some(now() * 1000),
            ..Default::default()
        };
        ListChanges {
            base_revision: revision,
            deltas: vec![Delta {
                ops,
                info: Some(info).into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    async fn post(&self, endpoint: &str, message: &impl protobuf::MessageFull) -> Result<Vec<u8>> {
        // Once, as a repeated change would be applied twice.
        let options = RequestOptions {
            once: true,
            ..Default::default()
        };
        let answer = self
            .session
            .spclient()
            .request_with_protobuf_and_options(
                &http::Method::POST,
                endpoint,
                None,
                message,
                &options,
            )
            .await?;
        Ok(answer.to_vec())
    }

    /// Puts a playlist into the library or takes it out.
    async fn list_playlist(&self, uri: &str, listed: bool) -> Result<()> {
        let request = self.session.spclient().get_rootlist(0, Some(10_000));
        let list = SelectedListContent::parse_from_bytes(&request.await?)
            .map_err(librespot_core::Error::from)?;
        let place = list.contents.items.iter().position(|i| i.uri() == uri);
        let op = match (place, listed) {
            (Some(index), false) => remove_op(index, list.contents.items[index].clone()),
            (None, true) => add_op(Some(0), vec![item(uri)]),
            _ => return Ok(()),
        };
        self.change_lists(list.revision, vec![op]).await
    }

    pub async fn edit_folders(&self, edit: &FolderEdit) -> Result<()> {
        let request = self.session.spclient().get_rootlist(0, Some(10_000));
        let list = SelectedListContent::parse_from_bytes(&request.await?)
            .map_err(librespot_core::Error::from)?;
        let ops = folders::ops(&list.contents.items, edit)?;
        self.change_lists(list.revision, ops).await
    }

    pub(crate) async fn change_lists(&self, revision: Option<Vec<u8>>, ops: Vec<Op>) -> Result<()> {
        let user = self.user();
        let endpoint = format!(
            "/playlist/v2/user/{}/rootlist/changes",
            urlencoding::encode(&user)
        );
        self.post(&endpoint, &self.changes(revision, ops)).await?;
        Ok(())
    }

    /// Returns the address of the new playlist.
    pub async fn create_playlist(&self, name: &str) -> Result<String> {
        let request = ListUpdateRequest {
            attributes: Some(ListAttributes {
                name: Some(name.to_string()),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        let answer = self.post("/playlist/v2/playlist", &request).await?;
        let reply =
            CreateListReply::parse_from_bytes(&answer).map_err(librespot_core::Error::from)?;
        let uri = reply.uri().to_string();
        self.list_playlist(&uri, true).await?;
        Ok(uri)
    }

    pub async fn edit_playlist(&self, uri: &str, edit: &Edit) -> Result<()> {
        let id = playlist_id(uri)?;
        let spclient = self.session.spclient();
        let list = SelectedListContent::parse_from_bytes(&spclient.get_playlist(&id).await?)
            .map_err(librespot_core::Error::from)?;
        let ops = ops(&list.contents.items, edit)?;
        if !ops.is_empty() {
            let changes = self.changes(list.revision, ops);
            spclient.post_playlist_changes(&id, &changes).await?;
        }
        Ok(())
    }

    /// Gives a playlist another cover, a square JPEG. Returns its address.
    pub async fn set_cover(&self, uri: &str, jpeg: Vec<u8>) -> Result<String> {
        let id = playlist_id(uri)?;
        let session = &self.session;
        let token = session.login5().auth_token().await?;
        let request = http::Request::post(UPLOAD_URL)
            .header(
                http::header::AUTHORIZATION,
                format!("{} {}", token.token_type, token.access_token),
            )
            .header(http::header::CONTENT_TYPE, "image/jpeg")
            .body(jpeg.into())
            .map_err(librespot_core::Error::from)?;
        let answer = session.http_client().request_body(request).await?;
        let upload_token = serde_json::from_slice::<serde_json::Value>(&answer)
            .ok()
            .and_then(|answer| Some(answer["uploadToken"].as_str()?.to_string()))
            .ok_or_else(|| Error::Other("Spotify did not take the picture".into()))?;
        let request = RegisterPlaylistImageRequest {
            upload_token: Some(upload_token),
            ..Default::default()
        };
        let endpoint = format!("/playlist/v2/playlist/{}/register-image", id.to_base62());
        let answer = self.post(&endpoint, &request).await?;
        let picture = RegisterPlaylistImageResponse::parse_from_bytes(&answer)
            .map_err(librespot_core::Error::from)?
            .picture
            .filter(|picture| picture.len() == 20)
            .ok_or_else(|| Error::Other("Spotify did not take the picture".into()))?;
        let url = self.image_url(&librespot_core::FileId::from(picture.as_slice()));
        self.edit_playlist(uri, &Edit::Picture(picture)).await?;
        Ok(url)
    }

    /// The words of a track with their times; `None` if there are none.
    pub async fn lyrics_of(&self, uri: &str) -> Result<Option<Vec<Line>>> {
        let SpotifyUri::Track { id } = SpotifyUri::from_uri(uri)? else {
            return Ok(None);
        };
        match self.session.spclient().get_lyrics(&id).await {
            Ok(answer) => Ok(lyrics::lines(&answer)),
            Err(e) if e.kind == librespot_core::error::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The address of a playlist with music like this track.
    pub async fn radio(&self, uri: &str) -> Result<String> {
        let uri = SpotifyUri::from_uri(uri)?;
        let answer = self.session.spclient().get_radio_for_track(&uri).await?;
        radio_uri(&answer)
            .ok_or_else(|| Error::Unavailable("Spotify has no radio for this song".into()))
    }

    /// The latest episodes of some podcasts, newest first.
    pub async fn new_episodes(&self, shows: &[String]) -> Result<Vec<NewEpisode>> {
        let shows: Vec<SpotifyUri> = shows
            .iter()
            .take(MAX_SHOWS)
            .filter_map(|uri| SpotifyUri::from_uri(uri).ok())
            .collect();
        let answers = request_batch(&self.session, &shows).await?;
        let mut episodes = Vec::new();
        for uri in &shows {
            let Some(data) = answers.get(&uri.to_uri()) else {
                continue;
            };
            let show = Show::from_bytes(data, uri)?;
            let latest = show.episodes.iter().take(PER_SHOW);
            episodes.extend(latest.map(|episode| (uri.to_uri(), job(episode.clone()))));
        }
        let jobs: Vec<Job> = episodes.iter().map(|(_, job)| job.clone()).collect();
        let details = self.details(&jobs[..jobs.len().min(BATCH)]).await?;
        let mut new: Vec<NewEpisode> = episodes
            .into_iter()
            .zip(details)
            .filter_map(|((show, job), details)| {
                Some(NewEpisode {
                    show,
                    job,
                    details: details?,
                })
            })
            .collect();
        new.sort_by_key(|episode| std::cmp::Reverse(episode.details.date));
        Ok(new)
    }
}

/// Texts of Spotify contain HTML.
pub fn plain(html: &str) -> String {
    let mut text = String::new();
    let mut tag: Option<String> = None;
    for c in html.chars() {
        match (&mut tag, c) {
            (None, '<') => tag = Some(String::new()),
            (None, c) => text.push(c),
            (Some(name), '>') => {
                let name = name.trim_start_matches('/').to_lowercase();
                if ["p", "br", "br/", "br /", "li"].contains(&name.as_str())
                    && !text.is_empty()
                    && !text.ends_with('\n')
                {
                    text.push('\n');
                }
                tag = None;
            }
            (Some(name), c) => name.push(c),
        }
    }
    let known = [
        ("&nbsp;", " "),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&#34;", "\""),
        // Last, or it would create new ones.
        ("&amp;", "&"),
    ];
    let text = known
        .iter()
        .fold(text, |text, (from, to)| text.replace(from, to));
    text.trim().to_string()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn items(uris: &[&str]) -> Vec<Item> {
        uris.iter().map(|uri| item(uri)).collect()
    }

    /// Does to a list what Spotify does.
    pub(crate) fn apply(mut list: Vec<Item>, ops: &[Op]) -> Vec<String> {
        for op in ops {
            match op.kind() {
                op::Kind::REM => {
                    let gone = list.remove(op.rem.from_index() as usize);
                    assert_eq!(gone.uri(), op.rem.items[0].uri());
                }
                op::Kind::ADD if op.add.add_last() => list.extend(op.add.items.clone()),
                op::Kind::ADD => {
                    let at = op.add.from_index() as usize;
                    list.splice(at..at, op.add.items.clone());
                }
                _ => {}
            }
        }
        list.iter().map(|item| item.uri().to_string()).collect()
    }

    #[test]
    fn edits_playlists() {
        let list = items(&["a", "b", "c", "b"]);
        let after = |edit: Edit| apply(list.clone(), &ops(&list, &edit).unwrap()).concat();
        assert_eq!(after(Edit::Add(vec!["d".into(), "e".into()])), "abcbde");
        assert_eq!(after(Edit::Remove(3, "b".into())), "abc");
        let moved = |from, to, uri: &str| {
            after(Edit::Move {
                from,
                to,
                uri: uri.into(),
            })
        };
        assert_eq!(moved(0, 2, "a"), "bcab");
        assert_eq!(moved(2, 0, "c"), "cabb");
        assert_eq!(moved(1, 1, "b"), "abcb");
        assert_eq!(moved(0, 99, "a"), "bcba");
        // Changed elsewhere: the nearest one counts.
        assert_eq!(after(Edit::Remove(0, "c".into())), "abb");
        assert!(ops(&list, &Edit::Remove(0, "x".into())).is_err());
        let unique: HashSet<&str> = list.iter().map(|item| item.uri()).collect();
        assert!(unique.len() < list.len());
        let tidy = ops(&list, &Edit::Tidy).unwrap();
        let mut rest = apply(list.clone(), &tidy);
        assert_eq!(rest[0], list[0].uri());
        assert_eq!(rest.len(), unique.len());
        rest.sort();
        rest.dedup();
        assert_eq!(rest.len(), unique.len());

        let picture = ops(&list, &Edit::Picture(vec![7; 20])).unwrap();
        let changed = &picture[0].update_list_attributes.new_attributes.values;
        assert_eq!(changed.picture(), [7; 20]);
        assert!(changed.name.is_none());

        let rename = ops(&list, &Edit::Rename("New".into())).unwrap();
        let state = &rename[0].update_list_attributes.new_attributes;
        assert_eq!(state.values.name(), "New");
        assert!(rename[0].write_to_bytes().is_ok());
    }

    #[test]
    fn finds_artists_and_albums_in_the_tracks() {
        let link = |uri: &str, name: &str| Link {
            uri: uri.into(),
            name: name.into(),
        };
        let track = |artists: &[Link], album: Link| {
            let uri = SpotifyUri::from_uri("spotify:track:4cOdK2wGLETKBW3PvgPWqT").unwrap();
            let mut details = Details::sample();
            details.artists = artists.to_vec();
            details.album = Some(album);
            (job(uri), details)
        };
        let (rain, sun) = (link("1", "Rain"), link("2", "Sun"));
        let tracks = [
            track(std::slice::from_ref(&sun), link("a", "Days")),
            track(&[sun.clone(), rain.clone()], link("a", "Days")),
            track(&[sun, link("3", "Moon")], link("b", "Rain Songs")),
        ];
        let (artists, albums) = derive(" rain", &tracks);
        let names = |list: &[Entry]| -> Vec<String> {
            list.iter().map(|entry| entry.title.clone()).collect()
        };
        assert_eq!(names(&artists), ["Rain", "Sun", "Moon"]);
        assert_eq!(names(&albums), ["Rain Songs", "Days"]);
        assert_eq!(albums[0].kind, Kind::Album);
    }

    #[test]
    fn builds_and_reads_addresses() {
        assert_eq!(
            search_uri(" never  gonna/give "),
            "spotify:search:never+gonna%2Fgive"
        );
        assert_eq!(Kind::of("spotify:show:1"), Some(Kind::Podcast));
        assert_eq!(Kind::of(crate::uri::LIKED_SONGS), Some(Kind::Playlist));
        assert_eq!(Kind::of("spotify:start-group:1:x"), None);
        assert_eq!(set_for("spotify:album:1").unwrap(), "collection");
        assert!(set_for("spotify:user:1").is_err());
        let radio = br#"{"total":1,"mediaItems":[{"uri":"spotify:playlist:37i9"}]}"#;
        assert_eq!(radio_uri(radio).as_deref(), Some("spotify:playlist:37i9"));
        assert_eq!(radio_uri(b"{}"), None);
    }

    #[test]
    fn removes_html() {
        assert_eq!(
            plain("<p>One &amp; <b>two</b></p><p>Three<br/>4 &amp;lt;</p>"),
            "One & two\nThree\n4 &lt;"
        );
    }
}
