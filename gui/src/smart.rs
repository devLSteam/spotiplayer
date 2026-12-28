//! Smart Shuffle: songs that fit are mixed into a playlist while it plays.
//! They come from the radio Spotify makes for some of its songs. The
//! playlist itself does not change.

use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use rand::seq::{IndexedRandom, SliceRandom};
use spotidownloader_core::browse::Kind;
use spotidownloader_core::uri::LIKED_SONGS;
use spotidownloader_core::{Client, Job, Result};
use spotidownloader_player::{Command, Context, Item};

use crate::source::Source;
use crate::{connect, library, playback, wishes, App, Controller};

/// Songs whose radio is asked for.
const SEEDS: usize = 2;
/// So long the same suggestions are good enough.
const FRESH: Duration = Duration::from_secs(24 * 60 * 60);

/// Albums are not mixed with anything.
pub fn fits(context: &Context) -> bool {
    context.uri == LIKED_SONGS || Kind::of(&context.uri) == Some(Kind::Playlist)
}

/// Takes from each list in turn, and each song only once.
fn in_turn(lists: Vec<Vec<Job>>, most: usize) -> Vec<Job> {
    let longest = lists.iter().map(Vec::len).max().unwrap_or(0);
    let mut seen = HashSet::new();
    (0..longest)
        .flat_map(|row| lists.iter().filter_map(move |list| list.get(row)))
        .filter(|job| seen.insert(job.uri.to_uri()))
        .take(most)
        .cloned()
        .collect()
}

async fn find(source: Source, seeds: Vec<String>) -> Result<Vec<Item>> {
    let mut lists = Vec::new();
    let mut failed = None;
    for seed in seeds {
        let radio = match source.radio(&seed).await {
            Ok(radio) => source.resolve(&radio).await,
            Err(e) => Err(e),
        };
        match radio {
            Ok(list) => lists.push(list.jobs),
            Err(e) => failed = Some(e),
        }
    }
    if let (true, Some(e)) = (lists.is_empty(), failed) {
        return Err(e);
    }
    let jobs = in_turn(lists, Client::DETAILS);
    let details = source.details(&jobs).await?;
    let items = jobs.iter().zip(details).map(|(job, details)| Item {
        suggested: true,
        ..connect::to_item(job.uri.to_uri(), details)
    });
    Ok(items.filter(|item| !item.title.is_empty()).collect())
}

/// What is new to the listener, in any order.
fn choose(mut found: Vec<Item>, own: &HashSet<String>, avoid: impl Fn(&Item) -> bool) -> Vec<Item> {
    found.retain(|item| !own.contains(&item.uri) && !avoid(item));
    found.shuffle(&mut rand::rng());
    found
}

/// Mixes something into this list, which is about to play.
pub fn mix(c: &Rc<Controller>, context: &Context, items: &[String]) {
    let songs: Vec<&String> = items
        .iter()
        .filter(|uri| Kind::of(uri) == Some(Kind::Track))
        .collect();
    let seeds = songs.choose_multiple(&mut rand::rng(), SEEDS);
    let seeds: Vec<String> = seeds.map(|uri| (*uri).clone()).collect();
    if seeds.is_empty() {
        return;
    }
    let mut own: HashSet<String> = items.iter().cloned().collect();
    own.extend(library::by_address(&context.uri).map_or_else(Vec::new, library::uris));
    let list = context.uri.clone();
    c.worker.ask_kept(
        format!("smart {list}"),
        FRESH,
        move |source| find(source, seeds),
        move |app: &App, answer| {
            if !playback::is_smart(&list) {
                return;
            }
            let found = match answer {
                Ok(found) => choose(found, &own, wishes::avoids),
                Err(e) => return app.set_notice(format!("No suggestions: {e}").into()),
            };
            if found.is_empty() {
                app.set_notice("Spotify has no suggestions for this list".into());
            }
            let found = found.into_iter().map(|item| Item {
                file: library::file(&item.uri),
                ..item
            });
            playback::send(Command::Suggest(found.collect()));
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_from_all_and_nothing_twice() {
        let job = |n: u32| Job::of(&format!("spotify:track:{}", crate::demo::id(n))).unwrap();
        let lists = vec![vec![job(1), job(2), job(3)], vec![job(4), job(1)]];
        let jobs = in_turn(lists, 3);
        let uris = |jobs: &[Job]| jobs.iter().map(|j| j.uri.to_uri()).collect::<Vec<_>>();
        assert_eq!(uris(&jobs), uris(&[job(1), job(4), job(2)]));
    }

    #[test]
    fn suggests_only_what_is_new() {
        let item = |uri: &str| Item {
            uri: uri.into(),
            ..Default::default()
        };
        let own = HashSet::from(["a".to_string()]);
        let found = choose(vec![item("a"), item("b"), item("c")], &own, |i| {
            i.uri == "c"
        });
        assert_eq!(found, [item("b")]);
    }
}
