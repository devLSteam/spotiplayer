use crate::{Error, Result};

/// The user's Liked Songs.
pub const LIKED_SONGS: &str = "spotify:collection:tracks";

/// Accepts native `spotify:...` URIs as well as `open.spotify.com` links
/// (including `/intl-de/`, `/user/<name>/playlist/...` and `/embed/...`
/// variants, with or without a scheme) and rewrites the latter into the
/// native form.
pub fn normalize_uri(input: &str) -> String {
    let trimmed = input.trim();
    let liked = trimmed == "spotify:collection"
        || (trimmed.starts_with("spotify:user:") && trimmed.ends_with(":collection"));
    if liked {
        return LIKED_SONGS.to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("spotify:") {
        // Browsers hand over spotify:track:1?si=2 or spotify://track/1.
        let rest = rest.split(['?', '#']).next().unwrap_or_default();
        return match rest.strip_prefix("//") {
            Some(path) => format!("spotify:{}", path.trim_matches('/').replace('/', ":")),
            None => format!("spotify:{rest}"),
        };
    }

    // Skip scheme and host: everything from the first path separator on.
    let path_start = match trimmed.find("://") {
        Some(pos) => trimmed[pos + 3..]
            .find('/')
            .map(|i| pos + 3 + i)
            .unwrap_or(0),
        None => 0,
    };
    let segments: Vec<&str> = trimmed[path_start..]
        .split(['/', '?', '#'])
        .filter(|s| !s.is_empty())
        .collect();

    for pair in segments.windows(2) {
        let kind = pair[0].to_lowercase();
        if kind == "collection" && pair[1] == "tracks" {
            return LIKED_SONGS.to_string();
        }
        if matches!(
            kind.as_str(),
            "track" | "album" | "playlist" | "episode" | "artist" | "show"
        ) {
            // Ids are case-sensitive, so only the keyword gets lowercased.
            return format!("spotify:{}:{}", kind, pair[1]);
        }
    }
    trimmed.to_string()
}

/// Whether [`normalize_uri`] or [`expand_short_link`] can make use of the text.
pub fn is_spotify_link(input: &str) -> bool {
    normalize_uri(input).starts_with("spotify:") || is_short_link(input)
}

/// The Spotify app for phones shares links like `https://spotify.link/x1Y2z3`.
pub fn is_short_link(input: &str) -> bool {
    let rest = input.trim();
    let rest = rest
        .strip_prefix("https://")
        .or_else(|| rest.strip_prefix("http://"))
        .unwrap_or(rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    ["spotify.link", "spotify.app.link"].contains(&host.to_lowercase().as_str())
}

/// Replaces a short link by the link it stands for. Blocking.
pub fn expand_short_link(input: &str) -> Result<String> {
    if !is_short_link(input) {
        return Ok(input.to_string());
    }
    let link = input.trim();
    let url = match link.split_once("://") {
        Some((_, rest)) => format!("https://{rest}"),
        None => format!("https://{link}"),
    };
    let (address, page) = crate::http::follow(&url)?;
    let page = plain(&page);
    let target = std::iter::once(address.as_str())
        .chain(links_to_spotify(&page))
        .find(|link| {
            let jam = crate::jam::token_in(link).is_some();
            jam || normalize_uri(link).starts_with("spotify:")
        })
        .map(str::to_string);
    target.ok_or_else(|| Error::Unsupported(format!("Could not open the short link {link}")))
}

/// Undoes the ways a page may write the slashes of an address in scripts or
/// parameters.
fn plain(page: &str) -> String {
    page.replace("\\/", "/")
        .replace("\\u002F", "/")
        .replace("%3A", ":")
        .replace("%2F", "/")
        .replace("%3F", "?")
}

/// Addresses in a page that forwards by script instead of by redirect.
fn links_to_spotify(page: &str) -> impl Iterator<Item = &str> {
    page.match_indices("https://open.spotify.com/")
        .map(|(start, _)| {
            let link = &page[start..];
            let end = link.find(['"', '\'', '<', '>', '&', '\\', ' ', '\n']);
            &link[..end.unwrap_or(link.len())]
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_spotify_links() {
        for link in [
            "https://spotify.link/AbC123",
            "spotify.link/AbC123",
            "https://open.spotify.com/intl-de/track/4cOdK2wGLETKBW3PvgPWqT?si=x",
            "spotify:track:4cOdK2wGLETKBW3PvgPWqT",
        ] {
            assert!(is_spotify_link(link), "{link}");
        }
        for text in [
            "Listen",
            "https://example.com/spotify.link/",
            "https://notspotify.link/a",
        ] {
            assert!(!is_spotify_link(text), "{text}");
        }
    }

    #[test]
    fn tidies_links_from_browsers() {
        for (link, uri) in [
            ("spotify:track:1", "spotify:track:1"),
            ("spotify:track:1?si=2&context=x", "spotify:track:1"),
            ("spotify://album/1/", "spotify:album:1"),
            ("spotify://", "spotify:"),
        ] {
            assert_eq!(normalize_uri(link), uri);
        }
    }

    #[test]
    fn reads_encoded_addresses() {
        let want = "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT";
        for page in [
            r#"{"url":"https:\/\/open.spotify.com\/track\/4cOdK2wGLETKBW3PvgPWqT"}"#,
            "?to=https%3A%2F%2Fopen.spotify.com%2Ftrack%2F4cOdK2wGLETKBW3PvgPWqT&x=1",
        ] {
            assert_eq!(links_to_spotify(&plain(page)).next(), Some(want), "{page}");
        }
    }

    #[test]
    fn finds_the_target_in_a_page() {
        let page = r#"<a href="https://open.spotify.com/">x</a>
            <meta content="https://open.spotify.com/album/2noRn2Aes5aoNVsU6iWThc?si=1&amp;b">"#;
        let found: Vec<_> = links_to_spotify(page).collect();
        assert_eq!(
            found,
            [
                "https://open.spotify.com/",
                "https://open.spotify.com/album/2noRn2Aes5aoNVsU6iWThc?si=1"
            ]
        );
    }

    #[test]
    fn rewrites_links() {
        let id = "37i9dQZF1DXcBWIGoYBM5M";
        let want = format!("spotify:playlist:{id}");
        for link in [
            format!("https://open.spotify.com/playlist/{id}"),
            format!("https://open.spotify.com/playlist/{id}?si=abc"),
            format!("https://open.spotify.com/intl-de/playlist/{id}#x"),
            format!("https://open.spotify.com/user/someone/playlist/{id}"),
            format!("https://open.spotify.com/embed/Playlist/{id}"),
            format!("open.spotify.com/playlist/{id}"),
            format!("  spotify:playlist:{id}\n"),
        ] {
            assert_eq!(normalize_uri(&link), want, "{link}");
        }
    }

    #[test]
    fn knows_the_liked_songs() {
        for link in [
            "https://open.spotify.com/collection/tracks",
            "https://open.spotify.com/intl-de/collection/tracks?si=x",
            "spotify:collection",
            "spotify:user:someone:collection",
            LIKED_SONGS,
        ] {
            assert_eq!(normalize_uri(link), LIKED_SONGS, "{link}");
        }
    }

    #[test]
    fn leaves_other_input_alone() {
        assert_eq!(normalize_uri(" hello "), "hello");
        assert_eq!(normalize_uri("https://example.com"), "https://example.com");
        assert_eq!(
            normalize_uri("open.spotify.com/track/"),
            "open.spotify.com/track/"
        );
    }
}
