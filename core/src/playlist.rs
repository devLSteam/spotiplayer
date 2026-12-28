//! Playlist files, which keep the order of the tracks for other players.

use crate::naming::directory_name;

pub struct Entry {
    pub artist: String,
    pub title: String,
    pub seconds: u32,
    /// Below the download folder, with `/` between the parts.
    pub file: String,
}

/// Folder below the download folder and name of the playlist file. It sits
/// next to the audio unless a pattern spreads that over other folders.
pub fn location(title: &str, pattern: &str) -> (Option<String>, String) {
    let name = directory_name(title);
    let file = format!("{name}.m3u8");
    (pattern.trim().is_empty().then_some(name), file)
}

/// The content of a playlist file in `folder`.
pub fn m3u(title: &str, folder: Option<&str>, entries: &[Entry]) -> String {
    let line = |text: &str| text.replace(['\r', '\n'], " ");
    let mut text = format!("#EXTM3U\n#PLAYLIST:{}\n", line(title));
    for entry in entries {
        let name = match entry.artist.as_str() {
            "" => entry.title.clone(),
            artist => format!("{artist} - {}", entry.title),
        };
        let file = match folder {
            None => entry.file.clone(),
            Some(folder) => entry
                .file
                .strip_prefix(&format!("{folder}/"))
                .map_or_else(|| format!("../{}", entry.file), str::to_string),
        };
        text += &format!("#EXTINF:{},{}\n{file}\n", entry.seconds, line(&name));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_playlists() {
        let entry = |file: &str| Entry {
            artist: "A".into(),
            title: "T".into(),
            seconds: 61,
            file: file.into(),
        };
        let (folder, name) = location("My: Mix", "");
        assert_eq!(
            (folder.as_deref(), name.as_str()),
            (Some("My- Mix"), "My- Mix.m3u8")
        );
        assert_eq!(location("Mix", "{title}"), (None, "Mix.m3u8".into()));
        let entries = [entry("My- Mix/a.ogg"), entry("B/b.ogg")];
        assert_eq!(
            m3u("My: Mix", folder.as_deref(), &entries),
            "#EXTM3U\n#PLAYLIST:My: Mix\n#EXTINF:61,A - T\na.ogg\n#EXTINF:61,A - T\n../B/b.ogg\n"
        );
        assert!(m3u("Mix", None, &entries).ends_with("\nB/b.ogg\n"));
    }
}
