//! Where music comes from: Spotify, or made up for the demo.

use std::{collections::HashMap, future::Future};

use spotiplayer_core::browse::{ArtistPage, Edit, Entry, Found, Library, NewEpisode};
use spotiplayer_core::canvas::Canvas;
use spotiplayer_core::categories::{Category, Tile};
use spotiplayer_core::connect::Order;
use spotiplayer_core::credits::Credits;
use spotiplayer_core::folders::FolderEdit;
use spotiplayer_core::jam::Jam;
use spotiplayer_core::people::{Activity, Blend, Profile};
use spotiplayer_core::sharing::Access;
use spotiplayer_core::tempo::Tempo;
use spotiplayer_core::Line;
use spotiplayer_core::{Client, Collection, Details, Job, Result};

use crate::{demo, marks::Mark};

#[derive(Clone)]
pub enum Source {
    Spotify(Client),
    Demo,
}

macro_rules! ask {
    ($self:ident, $client:ident => $real:expr, $demo:expr) => {
        match $self {
            Self::Spotify($client) => $real.await,
            Self::Demo => {
                // As long as an answer takes on a good connection.
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                $demo
            }
        }
    };
}

impl Source {
    pub async fn resolve(&self, link: &str) -> Result<Collection> {
        ask!(self, client => client.resolve(link, true), demo::resolve(link))
    }

    pub async fn details(&self, jobs: &[Job]) -> Result<Vec<Option<Details>>> {
        ask!(self, client => client.details(jobs), Ok(demo::details(jobs)))
    }
}

impl Source {
    pub async fn search(&self, query: &str) -> Result<Found> {
        ask!(self, client => client.search(query), Ok(demo::search(query)))
    }

    pub async fn artist(&self, uri: &str) -> Result<ArtistPage> {
        ask!(self, client => client.artist(uri), Ok(demo::artist(uri)))
    }

    /// All albums or singles of an artist.
    pub async fn releases(&self, uri: &str, singles: bool) -> Result<Vec<Entry>> {
        ask!(self, client => client.releases(uri, singles), Ok(demo::releases(uri, singles)))
    }

    /// Where the pictures of these are.
    pub async fn pictures(&self, uris: &[String]) -> Result<HashMap<String, String>> {
        ask!(self, client => client.pictures(uris), Ok(demo::pictures(uris)))
    }

    /// The artist without their music.
    pub async fn about(&self, uri: &str) -> Result<ArtistPage> {
        ask!(self, client => client.about(uri), Ok(demo::artist(uri)))
    }

    pub async fn library(&self, known: &Library) -> Result<Library> {
        ask!(self, client => client.library(known), Ok(demo::account(known)))
    }

    pub async fn set_saved(&self, uri: &str, saved: bool) -> Result<()> {
        ask!(self, client => client.set_saved(uri, saved), Ok(()))
    }

    pub async fn create_playlist(&self, name: &str) -> Result<String> {
        ask!(self, client => client.create_playlist(name), Ok(demo::new_playlist()))
    }

    pub async fn edit_playlist(&self, uri: &str, edit: &Edit) -> Result<()> {
        ask!(self, client => client.edit_playlist(uri, edit), Ok(()))
    }

    pub async fn set_cover(&self, uri: &str, jpeg: Vec<u8>) -> Result<String> {
        ask!(self, client => client.set_cover(uri, jpeg), Ok(format!("demo:{}", jpeg.len())))
    }

    pub async fn edit_folders(&self, edit: &FolderEdit) -> Result<()> {
        ask!(self, client => client.edit_folders(edit), Ok(()))
    }

    pub async fn jam(&self) -> Result<Option<Jam>> {
        ask!(self, client => client.jam(), Ok(demo::jam()))
    }

    pub async fn start_jam(&self) -> Result<Jam> {
        ask!(self, client => client.start_jam(), Ok(demo::start_jam(true)))
    }

    pub async fn join_jam(&self, link: &str) -> Result<Jam> {
        ask!(self, client => client.join_jam(link), {
            log::debug!("not joining {link}");
            Ok(demo::start_jam(false))
        })
    }

    pub async fn name_members(&self, mut jam: Jam) -> Result<Jam> {
        ask!(self, client => async {
            client.name_members(&mut jam).await;
            Ok(jam)
        }, Ok(jam))
    }

    pub async fn remove_from_jam(&self, jam: &Jam, member: &str) -> Result<()> {
        ask!(self, client => client.remove_from_jam(jam, member), Ok(()))
    }

    pub async fn set_jam_queue_only(&self, on: bool) -> Result<()> {
        ask!(self, client => client.set_jam_queue_only(on), Ok(()))
    }

    pub async fn set_jam_volume(&self, on: bool) -> Result<()> {
        ask!(self, client => client.set_jam_volume(on), Ok(()))
    }

    pub async fn order_in_jam(&self, jam: &Jam, order: &Order) -> Result<()> {
        ask!(self, client => client.order_in_jam(jam, order), Ok(()))
    }

    pub async fn leave_jam(&self, jam: &Jam) -> Result<()> {
        ask!(self, client => client.leave_jam(jam), {
            demo::leave_jam();
            Ok(())
        })
    }

    pub async fn categories(&self) -> Result<Vec<Tile>> {
        ask!(self, client => client.categories(), Ok(demo::categories()))
    }

    pub async fn category(&self, uri: &str) -> Result<Category> {
        ask!(self, client => client.category(uri), Ok(demo::category(uri)))
    }

    pub async fn canvas(&self, track: &str) -> Result<Option<Canvas>> {
        ask!(self, client => client.canvas(track), Ok(demo::canvas(track)))
    }

    pub async fn credits(&self, track: &str) -> Result<Credits> {
        ask!(self, client => client.credits(track), Ok(demo::credits(track)))
    }

    pub async fn profile(&self, uri: &str) -> Result<Profile> {
        ask!(self, client => client.profile(uri), Ok(demo::profile(uri)))
    }

    pub async fn followers(&self, uri: &str, following: bool) -> Result<Vec<Entry>> {
        ask!(self, client => client.followers(uri, following), Ok(demo::followers(uri, following)))
    }

    pub async fn follow(&self, uri: &str, follow: bool) -> Result<()> {
        ask!(self, client => client.follow(uri, follow), Ok(()))
    }

    pub async fn friends(&self) -> Result<Vec<Activity>> {
        ask!(self, client => client.friends(), Ok(demo::friends()))
    }

    pub async fn invite_to_blend(&self) -> Result<String> {
        ask!(self, client => client.invite_to_blend(), Ok(demo::invitation("blend/taste-match")))
    }

    pub async fn blend(&self, link: &str) -> Result<Blend> {
        ask!(self, client => client.blend(link), {
            log::debug!("not looking at {link}");
            Ok(Blend::Ready(demo::new_playlist()))
        })
    }

    pub async fn join_blend(&self, id: &str) -> Result<String> {
        ask!(self, client => client.join_blend(id), Ok(demo::new_playlist()))
    }

    pub async fn access(&self, uri: &str) -> Result<Access> {
        ask!(self, client => client.access(uri), Ok(demo::access()))
    }

    pub async fn set_access(&self, uri: &str, access: Access) -> Result<()> {
        ask!(self, client => client.set_access(uri, access), {
            demo::set_access(access);
            Ok(())
        })
    }

    pub async fn set_on_profile(&self, uri: &str, public: bool) -> Result<()> {
        ask!(self, client => client.set_on_profile(uri, public), Ok(()))
    }

    pub async fn invite(&self, uri: &str) -> Result<String> {
        ask!(self, client => client.invite(uri), Ok(demo::invitation("playlist")))
    }

    pub async fn accept_invitation(&self, link: &str) -> Result<String> {
        ask!(self, client => client.accept_invitation(link), Ok(demo::new_playlist()))
    }

    pub async fn marks(&self, mark: Mark) -> Result<Vec<String>> {
        match mark {
            Mark::Pinned => ask!(self, client => client.pins(), Ok(demo::pins())),
            Mark::Ignored => ask!(self, client => client.ignored(), Ok(Vec::new())),
        }
    }

    pub async fn set_mark(&self, mark: Mark, uri: &str, on: bool) -> Result<()> {
        match mark {
            Mark::Pinned => ask!(self, client => client.set_pinned(uri, on), Ok(())),
            Mark::Ignored => ask!(self, client => client.set_ignored(uri, on), Ok(())),
        }
    }

    pub async fn lyrics(&self, uri: &str) -> Result<Option<Vec<Line>>> {
        ask!(self, client => client.lyrics_of(uri), Ok(demo::lyrics(uri)))
    }

    /// How fast these songs are, as far as Spotify knows.
    pub async fn tempos(&self, uris: &[String]) -> Result<HashMap<String, Tempo>> {
        ask!(self, client => client.tempos(uris), Ok(demo::tempos(uris)))
    }

    pub async fn radio(&self, uri: &str) -> Result<String> {
        ask!(self, client => client.radio(uri), Ok(demo::radio(uri)))
    }

    pub async fn new_episodes(&self, shows: &[String]) -> Result<Vec<NewEpisode>> {
        ask!(self, client => client.new_episodes(shows), Ok(demo::new_episodes(shows)))
    }
}

/// What to do with a [`Source`] and what it gives.
pub trait Request<T>: Future<Output = Result<T>> + Send + 'static {}
impl<T, F: Future<Output = Result<T>> + Send + 'static> Request<T> for F {}
