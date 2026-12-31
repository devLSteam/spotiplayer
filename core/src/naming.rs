use std::path::{Path, PathBuf};

pub(crate) fn base_name(artist: &str, title: &str, number: Option<u32>) -> String {
    let mut name = if artist.trim().is_empty() {
        title.to_string()
    } else {
        format!("{artist} - {title}")
    };
    if let Some(number) = number {
        name = format!("{number:02}. {name}");
    }

    let sanitized = sanitize_filename(&name);
    if sanitized.is_empty() {
        "untitled".to_string()
    } else {
        sanitized
    }
}

pub fn sanitize_filename(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-' | '(' | ')' | '&' | ',' | '\'')
        {
            out.push(c);
        } else {
            out.push('-');
        }
    }
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    // File systems count bytes, up to 255. The ending needs some, too.
    const MOST: usize = 230;
    let mut size = 0;
    let fits = |c: &char| {
        size += c.len_utf8();
        size <= MOST
    };
    out.trim().chars().take(180).take_while(fits).collect()
}

/// Directory name for a collection. Unlike a file name it gets no extension,
/// so names like `..` would escape the output directory.
pub(crate) fn directory_name(raw: &str) -> String {
    let name = sanitize_filename(raw);
    if name.chars().all(|c| c == '.' || c == ' ') {
        "untitled".to_string()
    } else {
        name
    }
}

/// What a pattern for file names can contain.
pub(crate) struct Names<'a> {
    pub artist: &'a str,
    pub album_artist: &'a str,
    pub album: &'a str,
    pub title: &'a str,
    /// Name of the playlist or album; empty for single tracks.
    pub collection: &'a str,
    pub number: Option<u32>,
    pub disc: Option<u32>,
}

impl Names<'_> {
    fn get(&self, placeholder: &str) -> Option<String> {
        Some(match placeholder {
            "artist" => self.artist.to_string(),
            "album_artist" if self.album_artist.is_empty() => self.artist.to_string(),
            "album_artist" => self.album_artist.to_string(),
            "album" => self.album.to_string(),
            "title" => self.title.to_string(),
            "collection" => self.collection.to_string(),
            "number" => self.number.map(|n| format!("{n:02}")).unwrap_or_default(),
            "disc" => self.disc.map(|n| n.to_string()).unwrap_or_default(),
            _ => return None,
        })
    }

    /// Fills in one part of a pattern.
    fn fill(&self, part: &str) -> String {
        let mut out = String::new();
        let mut rest = part;
        let mut missing = false;
        while let Some((before, after)) = rest.split_once('{') {
            out += before;
            let value = after
                .split_once('}')
                .and_then(|(name, tail)| Some((self.get(name)?, tail)));
            match value {
                Some((value, tail)) => {
                    missing |= value.trim().is_empty();
                    out += &value;
                    rest = tail;
                }
                None => {
                    out.push('{');
                    rest = after;
                }
            }
        }
        out += rest;
        if missing {
            // Leaves no separator behind, as in " - Title".
            let separator = |c: char| matches!(c, ' ' | '-' | '.' | '_' | ',');
            out = out.trim_matches(separator).to_string();
        }
        out
    }
}

/// Says what is wrong with a pattern. An empty one means the usual names.
pub fn check_pattern(pattern: &str) -> Result<(), &'static str> {
    let pattern = pattern.trim();
    match pattern.rsplit(['/', '\\']).next() {
        _ if pattern.is_empty() => Ok(()),
        Some(file) if file.contains("{title}") => Ok(()),
        _ => Err("The file name must contain {title}"),
    }
}

/// Folder and file name, without extension, for a pattern such as
/// `{artist}/{album}/{number} {title}`.
pub(crate) fn from_pattern(pattern: &str, names: &Names) -> (Option<String>, String) {
    let mut parts: Vec<String> = pattern
        .split(['/', '\\'])
        .map(|part| names.fill(part.trim()))
        .collect();
    let file = directory_name(&parts.pop().unwrap_or_default());
    let folders: Vec<String> = parts
        .iter()
        .filter(|part| !part.trim().is_empty())
        // Windows drops dots at the end of folder names.
        .map(|part| directory_name(directory_name(part).trim_end_matches(['.', ' '])))
        .collect();
    ((!folders.is_empty()).then(|| folders.join("/")), file)
}

/// An example of the names a pattern leads to, or what is wrong with it.
pub fn example(pattern: &str) -> Result<String, &'static str> {
    check_pattern(pattern)?;
    let names = Names {
        artist: "Artist",
        album_artist: "Artist",
        album: "Album",
        title: "Title",
        collection: "Playlist",
        number: Some(1),
        disc: Some(1),
    };
    let (folder, file) = match pattern.trim() {
        "" => (Some("Playlist".to_string()), "Artist - Title".to_string()),
        pattern => from_pattern(pattern, &names),
    };
    let folder = folder.map(|folder| folder + "/").unwrap_or_default();
    Ok(format!("{folder}{file}.ogg"))
}

/// The `n`th name to try when files with the same name exist.
fn numbered(base: &str, n: u32, ext: &str) -> String {
    match n {
        1 => format!("{base}.{ext}"),
        n => format!("{base} ({n}).{ext}"),
    }
}

/// Lengths of the same track in different files vary a little.
const SAME_LENGTH_MS: u64 = 3000;

/// Finds an earlier download of a track. Its length tells it from others with
/// the same name.
pub fn find_existing(dir: &Path, base: &str, ext: &str, duration_ms: u32) -> Option<String> {
    (1..)
        .map(|n| numbered(base, n, ext))
        .take_while(|name| dir.join(name).exists())
        .find(|name| {
            crate::tags::duration_ms(&dir.join(name))
                .is_some_and(|found| found.abs_diff(duration_ms.into()) <= SAME_LENGTH_MS)
        })
}

pub(crate) fn unique_path(dir: &Path, base: &str, ext: &str) -> PathBuf {
    let mut n = 1;
    loop {
        let path = dir.join(numbered(base, n, ext));
        if !path.exists() {
            return path;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_names() {
        assert_eq!(base_name("A, B", "Song", None), "A, B - Song");
        assert_eq!(base_name("A", "Song", Some(3)), "03. A - Song");
        assert_eq!(base_name("", "Song", None), "Song");
        assert_eq!(base_name("", "", None), "untitled");
    }

    #[test]
    fn sanitizes() {
        assert_eq!(sanitize_filename("AC/DC: \"Live\"?"), "AC-DC- -Live-");
        assert_eq!(sanitize_filename("Motörhead"), "Motörhead");
        assert_eq!(sanitize_filename(&"a".repeat(300)).len(), 180);
        assert_eq!(sanitize_filename(&"ä".repeat(300)).len(), 230);
        assert_eq!(sanitize_filename(&"夜".repeat(300)).len(), 228);
        assert_eq!(directory_name(".."), "untitled");
        assert_eq!(directory_name(""), "untitled");
        assert_eq!(directory_name("Mix 1"), "Mix 1");
    }

    #[test]
    fn follows_patterns() {
        let mut names = Names {
            artist: "AC/DC",
            album_artist: "",
            album: "Live {title}...",
            title: "T.N.T.",
            collection: "",
            number: Some(3),
            disc: None,
        };
        let build = |pattern: &str, names: &Names| {
            let (folder, file) = from_pattern(pattern, names);
            (folder.unwrap_or_default(), file)
        };
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            build("{album_artist}/{album}/{number} {title}", &names),
            pair("AC-DC/Live -title-", "03 T.N.T.")
        );
        // Without a collection there is no folder for it.
        assert_eq!(build("{collection}/{title}", &names), pair("", "T.N.T."));
        assert_eq!(build("../{title}", &names), pair("untitled", "T.N.T."));
        assert_eq!(build("{x} {title}", &names).1, "-x- T.N.T.");
        names.number = None;
        assert_eq!(build("{number} - {artist}", &names).1, "AC-DC");
        assert!(check_pattern("").is_ok());
        assert!(check_pattern("{title}/{album}").is_err());
        assert_eq!(example("").unwrap(), "Playlist/Artist - Title.ogg");
        assert_eq!(
            example("{artist}/{number} {title}").unwrap(),
            "Artist/01 Title.ogg"
        );
    }

    #[test]
    fn finds_earlier_downloads_by_length() {
        let dir = tempfile::tempdir().unwrap();
        // A silent FLAC header: 44.1 kHz and the given number of samples.
        let flac = |name: &str, seconds: u64| {
            let mut data = b"fLaC\x80\0\0\x22".to_vec();
            data.extend([0x10, 0, 0x10, 0, 0, 0, 0, 0, 0, 0]);
            let info = (44_100u64 << 44) | (1 << 41) | (15 << 36) | (seconds * 44_100);
            data.extend(info.to_be_bytes());
            data.extend([0; 16]);
            std::fs::write(dir.path().join(name), data).unwrap();
        };
        let find = |ms| find_existing(dir.path(), "a", "flac", ms);
        assert_eq!(find(60_000), None);
        flac("a.flac", 200);
        flac("a (2).flac", 60);
        assert_eq!(find(200_500).as_deref(), Some("a.flac"));
        assert_eq!(find(61_000).as_deref(), Some("a (2).flac"));
        assert_eq!(find(90_000), None);
        // Broken files are downloaded again.
        std::fs::write(dir.path().join("a.flac"), b"?").unwrap();
        assert_eq!(find(200_000), None);
    }

    #[test]
    fn avoids_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            unique_path(dir.path(), "a", "ogg"),
            dir.path().join("a.ogg")
        );
        std::fs::write(dir.path().join("a.ogg"), b"").unwrap();
        assert_eq!(
            unique_path(dir.path(), "a", "ogg"),
            dir.path().join("a (2).ogg")
        );
    }
}
