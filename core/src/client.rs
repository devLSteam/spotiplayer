//! The connection to Spotify and what things are: links, songs, lists.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use librespot_audio::AudioFetchParams;
use librespot_core::authentication::Credentials;
use librespot_core::cache::Cache;
use librespot_core::{FileId, Session, SessionConfig, SpotifyUri};
use librespot_metadata::audio::{AudioItem, UniqueFields};
use librespot_metadata::image::Images;
use librespot_metadata::{request_batch, Album, Artist, Metadata, Playlist, Show};
use librespot_protocol::playlist4_external::SelectedListContent;
use protobuf::Message as _;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::browse::{plain, Link};
use crate::download::{CoverCache, Genres};
use crate::format::Offer;
use crate::local;
use crate::naming::directory_name;
use crate::people::Person;
use crate::tags::TrackTags;
use crate::uri::{expand_short_link, normalize_uri, LIKED_SONGS};
use crate::{Error, Result};

/// Albums and tracks to ask for at once.
pub(crate) const BATCH: usize = 50;
/// Items per page of the Liked Songs, and a limit in case they never end.
pub(crate) const PAGE: i32 = 300;
pub(crate) const MAX_PAGES: usize = 200;
/// Names, lyrics and genres are extras that must not hold up the rest.
pub(crate) const EXTRAS_TIMEOUT: Duration = Duration::from_secs(10);

/// One file to download.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    #[serde(with = "uri_text")]
    pub uri: SpotifyUri,
    /// Subdirectory of the output directory, for playlists and albums.
    pub subdir: Option<String>,
    /// Prefix the file name with the track number.
    pub numbered: bool,
    /// Album cover to save next to the audio; albums only, so players that
    /// look for an image in the folder can find one.
    pub cover_url: Option<String>,
}

impl Job {
    /// A single item, by its address.
    pub fn of(uri: &str) -> Result<Self> {
        Ok(Self {
            uri: SpotifyUri::from_uri(uri)?,
            subdir: None,
            numbered: false,
            cover_url: None,
        })
    }
}

mod uri_text {
    use librespot_core::SpotifyUri;
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(uri: &SpotifyUri, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&uri.to_uri())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<SpotifyUri, D::Error> {
        SpotifyUri::from_uri(&String::deserialize(d)?).map_err(D::Error::custom)
    }
}

/// What a link points to, before anything is downloaded.
#[derive(Clone, Debug)]
pub struct Collection {
    /// "Track", "Episode", "Playlist", "Album", "Artist", "Podcast" or
    /// "Audiobook".
    pub kind: &'static str,
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub cover_url: Option<String>,
    pub jobs: Vec<Job>,
    /// Text about a podcast or a playlist.
    pub about: String,
    /// The user may change this playlist.
    pub editable: bool,
}

/// What the name of a file depends on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Known {
    pub title: String,
    pub artist: String,
    pub album_artist: String,
    pub album: String,
    pub number: Option<u32>,
    pub disc: Option<u32>,
}

impl Known {
    pub(crate) fn new(tags: &TrackTags) -> Self {
        Self {
            title: tags.title.clone(),
            artist: tags.artist.clone(),
            album_artist: tags.album_artist.clone(),
            album: tags.album.clone(),
            number: tags.number,
            disc: tags.disc,
        }
    }
}

/// Metadata of a [`Job`], to show before it is downloaded.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Details {
    pub known: Known,
    pub duration_ms: u32,
    pub cover_url: Option<String>,
    pub offer: Offer,
    /// Unknown for episodes.
    pub album: Option<Link>,
    pub artists: Vec<Link>,
    /// What an episode is about.
    pub about: String,
    /// When an episode came out, in seconds since 1970.
    pub date: i64,
}

impl Details {
    /// Without any content, to try things out.
    #[doc(hidden)]
    pub fn sample() -> Self {
        Self {
            known: Known::default(),
            duration_ms: 0,
            cover_url: None,
            offer: Offer::sample(0),
            album: None,
            artists: Vec::new(),
            about: String::new(),
            date: 0,
        }
    }
}

/// A connected Spotify session.
#[derive(Clone)]
pub struct Client {
    pub(crate) session: Session,
    pub(crate) genres: Arc<Mutex<Genres>>,
    /// People by their account names.
    people: Arc<Mutex<HashMap<String, Person>>>,
    /// How many [`KeyClaim`]s there are.
    pub(crate) claims: Arc<watch::Sender<usize>>,
    pub(crate) covers: CoverCache,
}

/// While one exists, downloads do not ask Spotify for audio keys. It hands
/// out only so many, and playback comes first.
pub struct KeyClaim(pub(crate) Arc<watch::Sender<usize>>);

impl Drop for KeyClaim {
    fn drop(&mut self) {
        self.0.send_modify(|claims| *claims -= 1);
    }
}

/// The dependencies enable two crypto providers in rustls, which then panics
/// on the first connection unless one is chosen.
#[cfg(feature = "rustls")]
pub(crate) fn choose_crypto_provider() {
    // Fails when already set, i.e. on every connection but the first.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// `device` is how Spotify knows this one again; without it, every
/// connection is a new device.
pub async fn connect(
    access_token: &str,
    cache: Option<AudioCache>,
    device: Option<String>,
) -> Result<Client> {
    #[cfg(feature = "rustls")]
    choose_crypto_provider();

    // The fetch layer gives up waiting for a CDN range after 8 seconds by
    // default (minimum_download_size / minimum_throughput), which turns slow
    // stalls into spurious "deadline expired" failures. Allow half a minute;
    // longer waits only hide dead connections, which the retry loop handles.
    // Fails when already set, i.e. on every connect but the first.
    let _ = AudioFetchParams::set(AudioFetchParams {
        download_timeout: Duration::from_secs(30),
        // Gets through a tunnel, or an elevator.
        read_ahead_during_playback: Duration::from_secs(60),
        ..Default::default()
    });

    let default = SessionConfig::default();
    let config = SessionConfig {
        // Must be the client the token was issued to. The default differs on
        // Android, where Spotify then answers "invalid credentials".
        client_id: crate::auth::CLIENT_ID.to_string(),
        device_id: device.unwrap_or(default.device_id),
        ..default
    };
    let cache = cache.and_then(|cache| {
        let folder = Some(&cache.folder);
        // Works without it, too.
        Cache::new(None, None, folder, Some(cache.bytes))
            .inspect_err(|e| log::warn!("no cache for audio: {e}"))
            .ok()
    });
    let session = Session::new(config, cache);
    session
        .connect(Credentials::with_access_token(access_token), false)
        .await
        .map_err(Error::Connect)?;

    // The account type arrives shortly after the login.
    for _ in 0..50 {
        if session.get_user_attribute("type").is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let client = Client {
        session,
        genres: Default::default(),
        people: Default::default(),
        claims: Default::default(),
        covers: Default::default(),
    };
    client.check_account()?;
    Ok(client)
}

/// Keeps streamed audio in a folder, so that hearing it again costs no data.
/// The oldest goes when there is more than `bytes`.
#[derive(Clone, Debug)]
pub struct AudioCache {
    pub folder: PathBuf,
    pub bytes: u64,
}

fn picture_url(profile: &[u8]) -> Option<String> {
    let profile: serde_json::Value = serde_json::from_slice(profile).ok()?;
    let url = profile["image_url"].as_str()?;
    url.starts_with("https://").then(|| url.to_string())
}

impl Client {
    /// False once the connection is gone and [`connect`] is needed again.
    pub fn is_connected(&self) -> bool {
        !self.session.is_invalid()
    }

    /// For the player, which shares the connection.
    pub fn session(&self) -> Session {
        self.session.clone()
    }

    /// Lets the player go first, see [`KeyClaim`].
    pub fn claim_keys(&self) -> KeyClaim {
        self.claims.send_modify(|claims| *claims += 1);
        KeyClaim(self.claims.clone())
    }

    pub(crate) fn check_account(&self) -> Result<()> {
        match self.session.get_user_attribute("type") {
            Some(kind) if kind != "premium" => Err(Error::PremiumRequired(kind)),
            _ => Ok(()),
        }
    }

    /// Address of the user's profile picture, if they have one.
    pub async fn profile_picture(&self) -> Result<Option<String>> {
        let name = self.session.username();
        let name = urlencoding::encode(&name);
        let body = self
            .session
            .spclient()
            .get_user_profile(&name, Some(0), Some(0))
            .await?;
        Ok(picture_url(&body))
    }

    /// Looks up a link. Single tracks are only fetched when `details` is
    /// set, as downloading them does so anyway.
    pub async fn resolve(&self, input: &str, details: bool) -> Result<Collection> {
        self.check_account()?;
        let input = input.to_string();
        let link = run_blocking(move || expand_short_link(&input)).await?;
        let link = normalize_uri(&link);
        if link == LIKED_SONGS {
            return self.liked_songs().await;
        }
        let uri = SpotifyUri::from_uri(&link)?;
        match &uri {
            SpotifyUri::Track { .. } | SpotifyUri::Episode { .. } => {
                let kind = match uri {
                    SpotifyUri::Track { .. } => "Track",
                    _ => "Episode",
                };
                let (title, artist, cover_url) = if details {
                    let item = AudioItem::get_file(&self.session, uri.clone()).await?;
                    (item.name.clone(), artist_of(&item), cover_of(&item))
                } else {
                    Default::default()
                };
                Ok(Collection {
                    kind,
                    uri: uri.to_uri(),
                    title,
                    artist,
                    cover_url,
                    jobs: vec![Job {
                        uri,
                        subdir: None,
                        numbered: false,
                        cover_url: None,
                    }],
                    about: String::new(),
                    editable: false,
                })
            }
            SpotifyUri::Playlist { .. } => {
                let SpotifyUri::Playlist { id, .. } = &uri else {
                    unreachable!("just matched");
                };
                let answer = self.session.spclient().get_playlist(id).await?;
                let message = SelectedListContent::parse_from_bytes(&answer)
                    .map_err(librespot_core::Error::from)?;
                let playlist = Playlist::parse(&message, &uri)?;
                Ok(Collection {
                    kind: "Playlist",
                    uri: uri.to_uri(),
                    title: playlist.name().to_string(),
                    artist: self.owner(message.owner_username()).await,
                    cover_url: self.playlist_cover(&message.attributes),
                    jobs: collection_jobs(playlist.name(), playlist.tracks(), false, None),
                    about: plain(message.attributes.description()),
                    editable: playlist.capabilities.can_edit_items,
                })
            }
            SpotifyUri::Album { .. } => {
                let album = Album::get(&self.session, &uri).await?;
                let artist = join(album.artists.iter().map(|a| a.name.as_str()));
                let cover_url = self.largest_image(&album.covers);
                // Albums and singles both arrive here; the folder carries the
                // artist as well, so releases do not collide by title alone.
                let folder = if artist.trim().is_empty() {
                    album.name.clone()
                } else {
                    format!("{artist} - {}", album.name)
                };
                Ok(Collection {
                    kind: "Album",
                    uri: uri.to_uri(),
                    artist,
                    cover_url: cover_url.clone(),
                    jobs: collection_jobs(&folder, album.tracks(), true, cover_url),
                    title: album.name,
                    about: String::new(),
                    editable: false,
                })
            }
            SpotifyUri::Artist { .. } => self.discography(&uri).await,
            SpotifyUri::Show { .. } => {
                let show = Show::get(&self.session, &uri).await?;
                Ok(Collection {
                    kind: if show.is_audiobook {
                        "Audiobook"
                    } else {
                        "Podcast"
                    },
                    uri: uri.to_uri(),
                    artist: show.publisher.clone(),
                    cover_url: self.largest_image(&show.covers),
                    jobs: collection_jobs(&show.name, show.episodes.iter(), false, None),
                    title: show.name,
                    about: plain(&show.description),
                    editable: false,
                })
            }
            other => Err(Error::Unsupported(format!(
                "unsupported for download: {} ({})",
                other.item_type(),
                other.to_uri()
            ))),
        }
    }

    /// Who made a playlist, as others see them. Only an extra.
    async fn owner(&self, user: &str) -> String {
        if user.is_empty() || user == "spotify" {
            return if user.is_empty() { "" } else { "Spotify" }.to_string();
        }
        let person = self.person(user).await;
        person.map(|person| person.name).unwrap_or_default()
    }

    /// Somebody's name and picture, asked for only once. Only an extra.
    pub(crate) async fn person(&self, user: &str) -> Option<Person> {
        let known = |people: &Mutex<HashMap<String, Person>>| {
            let people = people.lock().unwrap_or_else(PoisonError::into_inner);
            people.get(user).cloned()
        };
        if let Some(person) = known(&self.people) {
            return Some(person);
        }
        let request = tokio::time::timeout(EXTRAS_TIMEOUT, self.look_up(user));
        let person = request.await.ok()?.ok()?;
        let mut people = self.people.lock().unwrap_or_else(PoisonError::into_inner);
        people.insert(user.to_string(), person.clone());
        Some(person)
    }

    /// All albums and singles of an artist, each in a folder of its own.
    async fn discography(&self, uri: &SpotifyUri) -> Result<Collection> {
        let artist = Artist::get(&self.session, uri).await?;
        let releases: Vec<SpotifyUri> = artist
            .albums_current()
            .chain(artist.singles_current())
            .cloned()
            .collect();
        let mut jobs: Vec<Job> = Vec::new();
        for uris in releases.chunks(BATCH) {
            let mut answers = request_batch(&self.session, uris).await?;
            for uri in uris {
                // Some are not offered in every country.
                let Some(data) = answers.remove(&uri.to_uri()) else {
                    log::warn!("no answer for {}", uri.to_uri());
                    continue;
                };
                let album = Album::from_bytes(&data, uri)?;
                let cover_url = self.largest_image(&album.covers);
                let tracks = collection_jobs(&album.name, album.tracks(), true, cover_url);
                let folder = directory_name(&artist.name);
                jobs.extend(tracks.into_iter().map(|job| Job {
                    subdir: job.subdir.map(|album| format!("{folder}/{album}")),
                    ..job
                }));
            }
        }
        if jobs.is_empty() {
            return Err(Error::Unavailable(format!(
                "Spotify lists no albums of {}",
                artist.name
            )));
        }
        Ok(Collection {
            kind: "Artist",
            uri: uri.to_uri(),
            artist: String::new(),
            cover_url: self
                .largest_image(&artist.portraits)
                .or_else(|| jobs[0].cover_url.clone()),
            jobs,
            title: artist.name,
            about: String::new(),
            editable: false,
        })
    }

    async fn liked_songs(&self) -> Result<Collection> {
        let mut songs = self.collection("collection").await?;
        // Saved albums are in there, too.
        songs.retain(|item| item.uri.starts_with("spotify:track:"));
        songs.sort_by_key(|item| std::cmp::Reverse(item.added_at));
        let uris: Vec<SpotifyUri> = songs
            .iter()
            .filter_map(|item| SpotifyUri::from_uri(&item.uri).ok())
            .collect();
        let title = "Liked Songs";
        Ok(Collection {
            kind: "Playlist",
            uri: LIKED_SONGS.to_string(),
            title: title.to_string(),
            artist: String::new(),
            cover_url: None,
            jobs: collection_jobs(title, uris.iter(), false, None),
            about: String::new(),
            editable: false,
        })
    }

    /// Asks for up to [`Client::DETAILS`] tracks at once. The answers are in
    /// the same order; `None` are those Spotify says nothing about.
    pub async fn details(&self, jobs: &[Job]) -> Result<Vec<Option<Details>>> {
        let uris: Vec<SpotifyUri> = jobs.iter().map(|job| job.uri.clone()).collect();
        let items = AudioItem::get_files(&self.session, &uris).await?;
        let details = |item: AudioItem| Details {
            album: album_link(&item),
            artists: artist_links(&item),
            about: match &item.unique_fields {
                UniqueFields::Episode { description, .. } => plain(description),
                _ => String::new(),
            },
            date: match &item.unique_fields {
                UniqueFields::Episode { publish_time, .. } => publish_time.as_timestamp_ms() / 1000,
                _ => 0,
            },
            known: Known::new(&tags_of(&item)),
            duration_ms: item.duration_ms,
            cover_url: cover_of(&item),
            offer: Offer {
                formats: item.files.keys().copied().collect(),
                duration_ms: item.duration_ms,
            },
        };
        // Spotify has nothing on files of the user but their address.
        Ok(items
            .into_iter()
            .zip(&uris)
            .map(|(item, uri)| item.map(details).or_else(|| local::details(uri)))
            .collect())
    }

    /// How many tracks to ask for at once.
    pub const DETAILS: usize = BATCH;

    pub(crate) fn largest_image(&self, images: &Images) -> Option<String> {
        images
            .iter()
            .max_by_key(|image| image.width)
            .map(|image| self.image_url(&image.id))
    }

    pub(crate) fn image_url(&self, id: &FileId) -> String {
        self.session
            .get_user_attribute("image-url")
            .unwrap_or_else(|| "https://i.scdn.co/image/{file_id}".to_string())
            .replace("{file_id}", &id.to_string())
    }
}

pub(crate) async fn run_blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| Error::Other(format!("worker failed: {e}")))?
}

/// Resolves an item, falling back to its alternatives when the original is
/// unavailable or has no files — the same idea as the player's
/// `find_available_alternative`.
pub(crate) async fn resolve_item(session: &Session, uri: SpotifyUri) -> Result<AudioItem> {
    let item = AudioItem::get_file(session, uri.clone()).await?;
    if item.availability.is_ok() && !item.files.is_empty() {
        return Ok(item);
    }

    // Other uploads of the same track, e.g. from different editions.
    for alternative in item.alternatives.into_iter().flat_map(|tracks| tracks.0) {
        if let Ok(candidate) = AudioItem::get_file(session, alternative).await {
            if candidate.availability.is_ok() && !candidate.files.is_empty() {
                return Ok(candidate);
            }
        }
    }

    Err(Error::Unavailable(match item.availability {
        Err(e) => format!("{} is unavailable: {e}", uri.to_uri()),
        Ok(()) => format!("{} has no audio files", uri.to_uri()),
    }))
}

fn collection_jobs<'a>(
    name: &str,
    tracks: impl Iterator<Item = &'a SpotifyUri>,
    numbered: bool,
    cover_url: Option<String>,
) -> Vec<Job> {
    let subdir = directory_name(name);
    tracks
        .map(|uri| Job {
            uri: uri.clone(),
            subdir: Some(subdir.clone()),
            numbered,
            cover_url: cover_url.clone(),
        })
        .collect()
}

fn join<'a>(names: impl Iterator<Item = &'a str>) -> String {
    names.collect::<Vec<_>>().join(", ")
}

/// Spotify lists artists once per role, e.g. as performer and as remixer.
fn join_unique<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let mut unique: Vec<&str> = Vec::new();
    for name in names {
        if !unique.contains(&name) {
            unique.push(name);
        }
    }
    unique.join(", ")
}

pub(crate) fn artist_of(item: &AudioItem) -> String {
    match &item.unique_fields {
        UniqueFields::Track { artists, .. } => join_unique(artists.iter().map(|a| a.name.as_str())),
        UniqueFields::Episode { show_name, .. } => show_name.clone(),
        UniqueFields::Local { artists, .. } => artists.clone().unwrap_or_default(),
    }
}

fn album_link(item: &AudioItem) -> Option<Link> {
    match &item.unique_fields {
        UniqueFields::Track {
            album, album_id, ..
        } => Some(Link {
            uri: album_id.to_uri(),
            name: album.clone(),
        }),
        _ => None,
    }
}

fn artist_links(item: &AudioItem) -> Vec<Link> {
    let UniqueFields::Track { artists, .. } = &item.unique_fields else {
        return Vec::new();
    };
    let mut links: Vec<Link> = Vec::new();
    for artist in artists.iter() {
        let link = Link {
            uri: artist.id.to_uri(),
            name: artist.name.clone(),
        };
        if !links.contains(&link) {
            links.push(link);
        }
    }
    links
}

pub(crate) fn cover_of(item: &AudioItem) -> Option<String> {
    item.covers
        .iter()
        .max_by_key(|cover| cover.width)
        .map(|cover| cover.url.clone())
}

pub(crate) fn tags_of(item: &AudioItem) -> TrackTags {
    let (album, album_artist, number, disc) = match &item.unique_fields {
        UniqueFields::Track {
            album,
            album_artists,
            number,
            disc_number,
            ..
        } => (
            album.clone(),
            album_artists.join(", "),
            Some(*number),
            Some(*disc_number),
        ),
        UniqueFields::Episode { show_name, .. } => (show_name.clone(), String::new(), None, None),
        UniqueFields::Local { album, .. } => {
            (album.clone().unwrap_or_default(), String::new(), None, None)
        }
    };
    let (year, isrc) = match &item.unique_fields {
        UniqueFields::Track { date, isrc, .. } => (Some(date.as_utc().year()), isrc.clone()),
        UniqueFields::Episode { publish_time, .. } => (Some(publish_time.as_utc().year()), None),
        UniqueFields::Local { .. } => (None, None),
    };
    // A missing date reads as year 0.
    let year = year.filter(|year| (1000..=9999).contains(year));
    TrackTags {
        title: item.name.clone(),
        artist: artist_of(item),
        album,
        album_artist,
        number,
        disc,
        cover: None,
        lyrics: None,
        year,
        genre: None,
        isrc,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_profile_picture() {
        let url = |json: &str| picture_url(json.as_bytes());
        assert_eq!(
            url(r#"{"name":"A","image_url":"https://i.scdn.co/image/ab"}"#).as_deref(),
            Some("https://i.scdn.co/image/ab")
        );
        assert_eq!(url(r#"{"name":"A"}"#), None);
        assert_eq!(url(r#"{"image_url":"file:///etc/passwd"}"#), None);
        assert_eq!(url("no json"), None);
    }

    #[cfg(feature = "rustls")]
    #[test]
    fn rustls_has_a_crypto_provider() {
        choose_crypto_provider();
        // Panics without one, as librespot's connections would.
        let _ = rustls::ClientConfig::builder();
    }

    #[test]
    fn names_artists_once() {
        assert_eq!(join_unique(["B", "A", "B"].into_iter()), "B, A");
    }
}
