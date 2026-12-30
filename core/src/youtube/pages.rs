//! Artists and podcasts.

use serde_json::{json, Value};

use super::*;
use crate::browse::ArtistPage;

/// The names of the shelves on the page of an artist.
const SINGLES: &str = "Singles & EPs";
const RELATED: &str = "Fans might also like";

pub fn artist(uri: &str) -> Result<ArtistPage> {
    let page = read_artist(uri, &browse(artist_id(uri)?)?)?;
    if let Err(e) = look_up_lengths(&page.popular) {
        log::warn!("songs without a length: {e}");
    }
    Ok(page)
}

/// The page of an artist does not tell how long the songs are, which seeking
/// needs.
fn look_up_lengths(jobs: &[Job]) -> Result<()> {
    let uris: Vec<String> = jobs.iter().map(|job| job.uri.to_uri()).collect();
    let ids: Vec<&str> = uris.iter().filter_map(|uri| track_id(uri)).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let answer = web("music/get_queue", json!({ "videoIds": ids }), None)?;
    set_lengths(jobs, &answer);
    Ok(())
}

fn set_lengths(jobs: &[Job], answer: &Value) {
    let songs = all(answer, "playlistPanelVideoRenderer");
    let mut known = known();
    for job in jobs {
        let uri = job.uri.to_uri();
        let same = |song: &&&Value| song["videoId"].as_str() == track_id(&uri);
        let song = songs.iter().find(same);
        let length = song.and_then(|song| length_ms(&words(&song["lengthText"])));
        if let (Some(length), Some(details)) = (length, known.get_mut(&uri)) {
            let new = describe(details.known.clone(), length, None);
            (details.duration_ms, details.offer) = (new.duration_ms, new.offer);
        }
    }
}

fn artist_id(uri: &str) -> Result<&str> {
    let id = uri.strip_prefix(ARTIST).filter(|id| is_token(id));
    id.ok_or_else(|| Error::Unsupported(format!("cannot open {uri}")))
}

fn shelf<'a>(answer: &'a Value, title: &str) -> Option<&'a Value> {
    let shelves = all(answer, "musicCarouselShelfRenderer").into_iter();
    let named =
        |shelf: &&Value| find(&shelf["header"], "title").map(words).as_deref() == Some(title);
    shelves.into_iter().find(named)
}

fn read_artist(uri: &str, answer: &Value) -> Result<ArtistPage> {
    let head = find(answer, "musicImmersiveHeaderRenderer")
        .or_else(|| find(answer, "musicVisualHeaderRenderer"))
        .ok_or_else(unknown)?;
    let name = words(&head["title"]);
    let popular = find(answer, "musicShelfRenderer").map(rows);
    let popular = popular.unwrap_or_default();
    remember(&popular);
    let on = |title: &str| {
        let mut found = shelf(answer, title).map(entries).unwrap_or_default();
        for entry in &mut found {
            if entry.kind == Kind::Album {
                entry.subtitle.clone_from(&name);
            }
        }
        found
    };
    let mut related = on(RELATED);
    related.retain(|entry| entry.kind == Kind::Artist);
    Ok(ArtistPage {
        uri: uri.to_string(),
        cover_url: cover(&head["thumbnail"]),
        about: words(&head["description"]),
        popular: popular.into_iter().map(|(job, _)| job).collect(),
        albums: on("Albums"),
        singles: on(SINGLES),
        related,
        name,
    })
}

/// All albums or singles of an artist.
pub fn releases(uri: &str, singles: bool) -> Result<Vec<Entry>> {
    let answer = browse(artist_id(uri)?)?;
    let page = read_artist(uri, &answer)?;
    let (title, shown) = match singles {
        true => (SINGLES, page.singles),
        false => ("Albums", page.albums),
    };
    // The page shows ten, and leads to the others if there are more.
    let more = shelf(&answer, title).and_then(|shelf| find(&shelf["header"], "browseEndpoint"));
    let Some(id) = more.and_then(|more| more["browseId"].as_str()) else {
        return Ok(shown);
    };
    let params = more.map(|more| &more["params"]);
    let answer = web(
        "browse",
        json!({ "browseId": id, "params": params }),
        session().as_ref(),
    )?;
    let mut found = Vec::new();
    if let Some(grid) = find(&answer, "gridRenderer") {
        each_page(grid, |page| found.extend(entries(page)))?;
    }
    found.retain(|entry| entry.kind == Kind::Album);
    for entry in &mut found {
        entry.subtitle.clone_from(&page.name);
    }
    Ok(if found.is_empty() { shown } else { found })
}

/// An episode in the list of a podcast.
pub(super) fn episode(value: &Value) -> Option<(Job, Details)> {
    let id = value["onTap"]["watchEndpoint"]["videoId"].as_str()?;
    let job = Job::of(&format!("{EPISODE}{id}"))
        .ok()
        .filter(|_| is_token(id))?;
    let progress = &value["playbackProgress"]["musicPlaybackProgressRenderer"];
    let known = Known {
        title: words(&value["title"]),
        ..Default::default()
    };
    let length = spoken_length(&words(&progress["durationText"]));
    let mut details = describe(
        known,
        length.unwrap_or_default(),
        cover(&value["thumbnail"]),
    );
    details.about = words(&value["description"]);
    Some((job, details))
}

/// "1 hr 5 min", "48 min" or "1:02:03" in milliseconds.
fn spoken_length(text: &str) -> Option<u32> {
    let text = text.trim_matches([' ', '•']);
    if let Some(length) = length_ms(text) {
        return Some(length);
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut seconds = 0;
    for part in words.chunks(2) {
        let [number, unit] = part else { return None };
        let unit = match *unit {
            unit if unit.starts_with('h') => 3600,
            unit if unit.starts_with('m') => 60,
            unit if unit.starts_with('s') => 1,
            _ => return None,
        };
        seconds += number.parse::<u32>().ok()?.checked_mul(unit)?;
    }
    (seconds > 0).then(|| seconds.saturating_mul(1000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_lengths_of_episodes() {
        assert_eq!(spoken_length(" • 1 hr 5 min"), Some(3_900_000));
        assert_eq!(spoken_length("48 min"), Some(2_880_000));
        assert_eq!(spoken_length("1:02:03"), Some(3_723_000));
        assert_eq!(spoken_length("soon"), None);
        assert_eq!(spoken_length(""), None);
    }

    #[test]
    fn reads_the_page_of_an_artist() {
        let tile = |id: &str, title: &str| {
            json!({ "musicTwoRowItemRenderer": {
                "title": { "runs": [{ "text": title }] },
                "navigationEndpoint": { "browseEndpoint": { "browseId": id } },
            } })
        };
        let shelf = |title: &str, tile: Value| {
            json!({ "musicCarouselShelfRenderer": {
                "header": { "title": { "runs": [{ "text": title }] } },
                "contents": [tile],
            } })
        };
        let answer = json!({
            "header": { "musicImmersiveHeaderRenderer": {
                "title": { "runs": [{ "text": "Ida" }] },
                "description": { "runs": [{ "text": "Sings" }] },
            } },
            "contents": [
                shelf("Albums", tile("MPREb_1", "First")),
                shelf(RELATED, tile("UC_2", "Otto")),
            ],
        });
        let page = read_artist("spotify:yt-artist:UC_1", &answer).unwrap();
        assert_eq!((page.name.as_str(), page.about.as_str()), ("Ida", "Sings"));
        assert_eq!(page.albums[0].subtitle, "Ida");
        assert_eq!(page.related[0].uri, "spotify:yt-artist:UC_2");
        assert!(page.singles.is_empty() && page.popular.is_empty());
    }

    #[test]
    fn fills_in_lengths() {
        let job = Job::of("spotify:yt-track:no_length").unwrap();
        remember(&[(job.clone(), describe(Known::default(), 0, None))]);
        let song = json!({
            "videoId": "no_length",
            "lengthText": { "runs": [{ "text": "4:02" }] },
        });
        let answer = json!([{ "content": { "playlistPanelVideoRenderer": song } }]);
        set_lengths(std::slice::from_ref(&job), &answer);
        assert_eq!(details(&job).unwrap().duration_ms, 242_000);
    }

    #[test]
    #[ignore = "asks YouTube Music"]
    fn works_with_the_real_thing() {
        let found = search("daft punk").unwrap();
        let artist = &found.artists[0];
        let page = super::artist(&artist.uri).unwrap();
        assert_eq!(page.name, "Daft Punk");
        assert!(!page.popular.is_empty() && !page.related.is_empty());
        for job in &page.popular {
            assert!(super::super::details(job).unwrap().duration_ms > 0);
        }
        let albums = releases(&artist.uri, false).unwrap();
        assert!(albums.len() >= page.albums.len());
        let found = search("history podcast").unwrap();
        let show = resolve(&found.podcasts[0].uri).unwrap();
        assert_eq!(show.kind, "Podcast");
        let details = details(&show.jobs[0]).unwrap();
        assert!(!details.known.title.is_empty() && details.duration_ms > 0);
    }
}
