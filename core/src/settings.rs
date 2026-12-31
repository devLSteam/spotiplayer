//! User preferences of the graphical front end.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::studio::Studio;
use crate::{FormatPreference, Quality, Result};

/// How the pictures of the visualizer look.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VisualStyle {
    /// Flat shapes in strong colors.
    #[default]
    Modern,
    /// Lines of light with trails.
    Milkdrop,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub output_dir: Option<PathBuf>,
    /// Where the files are that playlists contain besides songs of Spotify.
    pub local_dir: Option<PathBuf>,
    pub format: FormatPreference,
    pub quality: Quality,
    /// Tracks to take from each playlist or album; 0 means all.
    pub limit: usize,
    pub write_tags: bool,
    /// Pause between tracks, so Spotify does not rate-limit the downloads.
    pub pace: bool,
    /// The shortest and the longest pause, in seconds.
    pub pace_seconds: (u64, u64),
    /// Leave out tracks whose file is already there.
    pub skip_existing: bool,
    /// Write a playlist file for playlists.
    pub playlist_file: bool,
    pub lyrics: bool,
    /// Tell the user when all downloads have ended.
    pub notify: bool,
    /// Download only while connected to Wi-Fi; used on Android.
    pub wifi_only: bool,
    /// Pattern for folders and file names; empty for the usual ones.
    pub pattern: String,
    /// Streaming quality in kbit/s: 96, 160 or 320.
    pub wifi_kbps: u32,
    pub mobile_kbps: u32,
    /// Play all tracks equally loud.
    pub normalise: bool,
    /// Space for music that was streamed, in megabytes; 0 keeps nothing.
    pub cache_mb: u32,
    /// From 0 to 1; phones have their own.
    pub volume: f32,
    /// The user knows about the account.
    pub welcomed: bool,
    /// Works without Spotify until somebody logs in there.
    pub without_spotify: bool,
    /// Other devices of the user may work this one.
    pub remote: bool,
    /// Closing the window of a computer does not end the app.
    pub stays: bool,
    /// How wide the library beside the pages is; 0 for the usual width.
    pub library_width: u32,
    /// The family of the font; empty for the usual one.
    pub font: String,
    /// The color of buttons, like #1ed760; empty for the usual one.
    pub accent: String,
    /// The design: light or system; empty for the dark one.
    pub theme: String,
    /// The icon of the app, like night; empty for the usual one.
    pub icon: String,
    /// Show the big lyrics with moving colors and lines.
    pub lively_lyrics: bool,
    /// Show the moving pictures of songs in the big player.
    pub canvas: bool,
    /// Show pictures that are made from the sound instead of the cover.
    pub visualizer: bool,
    pub visual_style: VisualStyle,
    /// Let the phone answer touches.
    pub haptics: bool,
    /// 0 is light, 1 medium and 2 strong.
    pub haptic_strength: u32,
    /// Also while a list scrolls.
    pub haptic_scrolling: bool,
    /// Pictures per second on the phone; 0 leaves it to the system.
    pub frame_rate: u32,
    /// Shows no podcasts on the phone.
    pub hide_podcasts: bool,
    /// How long one song goes over into the next, in seconds.
    pub crossfade: u32,
    /// How much later this device is heard than it says, when several play
    /// in time.
    pub lag_ms: i32,
    /// Decibels for each band of the equalizer.
    pub equalizer: [f32; 6],
    pub studio: Studio,
    /// Show how the app is doing.
    pub debug: bool,
}

/// Pauses to choose from; the first is the usual one.
pub const PACES: [(u64, u64); 3] = [(3, 5), (10, 20), (30, 60)];

impl Default for Settings {
    fn default() -> Self {
        Self {
            output_dir: None,
            local_dir: None,
            format: FormatPreference::Best,
            quality: Quality::Best,
            limit: 0,
            write_tags: true,
            pace: true,
            pace_seconds: PACES[0],
            skip_existing: true,
            playlist_file: true,
            lyrics: true,
            notify: true,
            wifi_only: false,
            pattern: String::new(),
            wifi_kbps: 320,
            mobile_kbps: 160,
            normalise: true,
            cache_mb: 500,
            volume: 1.0,
            welcomed: false,
            without_spotify: false,
            remote: false,
            stays: true,
            library_width: 0,
            font: String::new(),
            accent: String::new(),
            theme: String::new(),
            icon: String::new(),
            lively_lyrics: true,
            canvas: true,
            visualizer: false,
            visual_style: VisualStyle::Modern,
            haptics: true,
            haptic_strength: 1,
            haptic_scrolling: true,
            frame_rate: 0,
            hide_podcasts: false,
            crossfade: 0,
            lag_ms: 0,
            equalizer: [0.0; 6],
            studio: Studio::default(),
            debug: false,
        }
    }
}

impl Settings {
    /// Missing or unreadable settings fall back to the defaults.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text =
            serde_json::to_string_pretty(self).map_err(|e| crate::Error::Other(e.to_string()))?;
        // Half a file would bring back the defaults.
        let new = path.with_extension("new");
        std::fs::write(&new, text)?;
        Ok(std::fs::rename(new, path)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_tolerates_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/settings.json");
        assert_eq!(Settings::load(&path), Settings::default());

        let settings = Settings {
            output_dir: Some("/music".into()),
            local_dir: Some("/files".into()),
            format: FormatPreference::Flac,
            quality: Quality::Normal,
            limit: 5,
            write_tags: false,
            pace: false,
            pace_seconds: PACES[2],
            skip_existing: false,
            playlist_file: false,
            lyrics: false,
            notify: false,
            wifi_only: true,
            pattern: "{title}".into(),
            wifi_kbps: 160,
            mobile_kbps: 96,
            normalise: false,
            cache_mb: 0,
            volume: 0.5,
            welcomed: true,
            without_spotify: true,
            remote: true,
            stays: false,
            library_width: 400,
            font: "Some Font".into(),
            accent: "#4c9dff".into(),
            theme: "light".into(),
            icon: "night".into(),
            lively_lyrics: false,
            canvas: false,
            visualizer: true,
            visual_style: VisualStyle::Milkdrop,
            haptics: false,
            haptic_strength: 2,
            haptic_scrolling: false,
            frame_rate: 120,
            hide_podcasts: true,
            crossfade: 6,
            lag_ms: 30,
            equalizer: [1.0, 0.0, 0.0, 0.0, 0.0, -2.0],
            studio: Studio {
                tempo: 0.8,
                ..Default::default()
            },
            debug: true,
        };
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), settings);

        std::fs::write(&path, r#"{"format":"mp3"}"#).unwrap();
        let partial = Settings::load(&path);
        assert_eq!(partial.format, FormatPreference::Mp3);
        assert!(partial.write_tags);
        assert!(partial.pace && partial.skip_existing);

        std::fs::write(&path, "garbage").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
    }

    #[test]
    fn takes_over_the_settings_of_1_6() {
        let old = r#"{"output_dir":"/music","format":"flac","quality":"normal","limit":7,
            "write_tags":false,"pace":false,"skip_existing":false,"playlist_file":false,
            "lyrics":false,"notify":false,"wifi_only":true,"pattern":"{title}"}"#;
        let read: Settings = serde_json::from_str(old).unwrap();
        let expected = Settings {
            output_dir: Some("/music".into()),
            format: FormatPreference::Flac,
            quality: Quality::Normal,
            limit: 7,
            write_tags: false,
            pace: false,
            skip_existing: false,
            playlist_file: false,
            lyrics: false,
            notify: false,
            wifi_only: true,
            pattern: "{title}".into(),
            ..Settings::default()
        };
        assert_eq!(read, expected);
    }
}
