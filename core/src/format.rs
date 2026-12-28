use std::collections::HashMap;

use librespot_core::FileId;
use librespot_metadata::audio::{AudioFileFormat, AudioFiles};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FormatPreference {
    #[default]
    Best,
    Ogg,
    Mp3,
    Flac,
}

impl FormatPreference {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "best" => Some(Self::Best),
            "ogg" => Some(Self::Ogg),
            "mp3" => Some(Self::Mp3),
            "flac" => Some(Self::Flac),
            _ => None,
        }
    }

    /// Whether a file with this extension is what the user asked for.
    pub fn accepts(self, extension: &str) -> bool {
        match self {
            Self::Best => true,
            Self::Ogg => extension == "ogg",
            Self::Mp3 => extension == "mp3",
            Self::Flac => extension == "flac",
        }
    }

    fn priority(self) -> &'static [AudioFileFormat] {
        use AudioFileFormat::*;
        match self {
            Self::Best => &[
                FLAC_FLAC_24BIT,
                FLAC_FLAC,
                OGG_VORBIS_320,
                MP3_320,
                MP3_256,
                OGG_VORBIS_160,
                MP3_160,
                MP3_160_ENC,
                OGG_VORBIS_96,
                MP3_96,
            ],
            Self::Ogg => &[OGG_VORBIS_320, OGG_VORBIS_160, OGG_VORBIS_96],
            Self::Mp3 => &[MP3_320, MP3_256, MP3_160, MP3_160_ENC, MP3_96],
            Self::Flac => &[FLAC_FLAC_24BIT, FLAC_FLAC],
        }
    }
}

/// The highest bitrate to download. Does not apply when FLAC is asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    #[default]
    Best,
    High,
    Normal,
    Low,
}

impl Quality {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "best" => Some(Self::Best),
            "320" => Some(Self::High),
            "160" => Some(Self::Normal),
            "96" => Some(Self::Low),
            _ => None,
        }
    }

    fn allows(self, format: AudioFileFormat) -> bool {
        let limit = match self {
            Self::Best => return true,
            Self::High => 320,
            Self::Normal => 160,
            Self::Low => 96,
        };
        bitrate(format) <= limit
    }
}

/// In kbit/s. Lossless files vary with the music; these are typical values.
fn bitrate(format: AudioFileFormat) -> u32 {
    use AudioFileFormat::*;
    match format {
        FLAC_FLAC_24BIT => 1700,
        FLAC_FLAC => 900,
        OGG_VORBIS_320 | MP3_320 => 320,
        MP3_256 => 256,
        OGG_VORBIS_160 | MP3_160 | MP3_160_ENC => 160,
        _ => 96,
    }
}

/// Picks the best offered format within the quality, or the smallest one above
/// it. When the preferred type is missing, any other known one is used.
pub(crate) fn choose(
    offered: impl Fn(AudioFileFormat) -> bool,
    pref: FormatPreference,
    quality: Quality,
) -> Option<AudioFileFormat> {
    let quality = match pref {
        FormatPreference::Flac => Quality::Best,
        _ => quality,
    };
    [pref, FormatPreference::Best].into_iter().find_map(|pref| {
        let candidates = || pref.priority().iter().copied().filter(|f| offered(*f));
        candidates()
            .find(|f| quality.allows(*f))
            .or_else(|| candidates().min_by_key(|f| bitrate(*f)))
    })
}

pub(crate) fn select_format(
    files: &HashMap<AudioFileFormat, FileId>,
    pref: FormatPreference,
    quality: Quality,
) -> Option<(AudioFileFormat, FileId)> {
    let format = choose(|f| files.contains_key(&f), pref, quality)?;
    Some((format, files[&format]))
}

/// What Spotify offers for a track, to estimate the size of a download.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Offer {
    #[serde(with = "format_names")]
    pub(crate) formats: Vec<AudioFileFormat>,
    pub(crate) duration_ms: u32,
}

/// Stores formats under their names, skipping those that are not known.
mod format_names {
    use super::{AudioFileFormat, FormatPreference};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(formats: &[AudioFileFormat], s: S) -> Result<S::Ok, S::Error> {
        let names: Vec<String> = formats.iter().map(|f| format!("{f:?}")).collect();
        names.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<AudioFileFormat>, D::Error> {
        let names = Vec::<String>::deserialize(d)?;
        let known = FormatPreference::Best.priority().iter().copied();
        Ok(known
            .filter(|f| names.contains(&format!("{f:?}")))
            .collect())
    }
}

impl Offer {
    /// Made up, for previews without a connection.
    pub fn sample(duration_ms: u32) -> Self {
        use AudioFileFormat::*;
        Self {
            formats: vec![FLAC_FLAC, OGG_VORBIS_320, OGG_VORBIS_160, OGG_VORBIS_96],
            duration_ms,
        }
    }

    /// The approximate size in bytes; `None` if nothing is offered.
    pub fn estimate(&self, pref: FormatPreference, quality: Quality) -> Option<u64> {
        let format = choose(|f| self.formats.contains(&f), pref, quality)?;
        // kbit/s × ms = bits
        Some(u64::from(bitrate(format)) * u64::from(self.duration_ms) / 8)
    }
}

pub(crate) fn data_rate(format: AudioFileFormat) -> usize {
    use AudioFileFormat::*;
    // Same table the player uses (kbps × 1024 bytes).
    let kbps: f64 = match format {
        OGG_VORBIS_96 => 12.,
        OGG_VORBIS_160 => 20.,
        OGG_VORBIS_320 => 40.,
        MP3_256 => 32.,
        MP3_320 => 40.,
        MP3_160 | MP3_160_ENC => 20.,
        MP3_96 => 12.,
        FLAC_FLAC => 112., // assume ~900 kbit/s on average, as the player does
        FLAC_FLAC_24BIT => 3.,
        _ => 40.,
    };
    (kbps * 1024.).ceil() as usize
}

pub(crate) fn extension(format: AudioFileFormat) -> &'static str {
    if AudioFiles::is_ogg_vorbis(format) {
        "ogg"
    } else if AudioFiles::is_mp3(format) {
        "mp3"
    // `is_flac` does not know the 24-bit variant.
    } else if AudioFiles::is_flac(format) || format == AudioFileFormat::FLAC_FLAC_24BIT {
        "flac"
    } else {
        "bin"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AudioFileFormat::*;

    fn pick(offered: &[AudioFileFormat], pref: FormatPreference) -> Option<AudioFileFormat> {
        pick_at(offered, pref, Quality::Best)
    }

    fn pick_at(
        offered: &[AudioFileFormat],
        pref: FormatPreference,
        quality: Quality,
    ) -> Option<AudioFileFormat> {
        let files = offered
            .iter()
            .map(|f| (*f, FileId::from(&[0u8; 20][..])))
            .collect();
        select_format(&files, pref, quality).map(|(format, _)| format)
    }

    #[test]
    fn prefers_highest_quality() {
        use FormatPreference::*;
        let all = [OGG_VORBIS_96, OGG_VORBIS_320, MP3_160, MP3_256, FLAC_FLAC];
        assert_eq!(pick(&all, Best), Some(FLAC_FLAC));
        assert_eq!(pick(&all, Ogg), Some(OGG_VORBIS_320));
        assert_eq!(pick(&all, Mp3), Some(MP3_256));
        assert_eq!(pick(&all, Flac), Some(FLAC_FLAC));
    }

    #[test]
    fn limits_the_quality() {
        use FormatPreference::{Best, Flac, Mp3, Ogg};
        let all = [
            FLAC_FLAC,
            OGG_VORBIS_320,
            OGG_VORBIS_160,
            OGG_VORBIS_96,
            MP3_256,
        ];
        assert_eq!(pick_at(&all, Best, Quality::High), Some(OGG_VORBIS_320));
        assert_eq!(pick_at(&all, Best, Quality::Normal), Some(OGG_VORBIS_160));
        assert_eq!(pick_at(&all, Ogg, Quality::Low), Some(OGG_VORBIS_96));
        assert_eq!(pick_at(&all, Flac, Quality::Low), Some(FLAC_FLAC));
        // Nothing small enough: the format matters more than the bitrate.
        assert_eq!(pick_at(&all, Mp3, Quality::Low), Some(MP3_256));
        assert_eq!(pick_at(&[FLAC_FLAC], Best, Quality::Low), Some(FLAC_FLAC));
    }

    #[test]
    fn estimates_the_size() {
        let offer = Offer::sample(200_000);
        let size = |pref, quality| offer.estimate(pref, quality);
        assert_eq!(size(FormatPreference::Ogg, Quality::Best), Some(8_000_000));
        assert_eq!(size(FormatPreference::Best, Quality::Low), Some(2_400_000));
        assert_eq!(
            size(FormatPreference::Best, Quality::Best),
            Some(22_500_000)
        );
        let none = Offer {
            formats: vec![],
            duration_ms: 1,
        };
        assert_eq!(none.estimate(FormatPreference::Best, Quality::Best), None);
    }

    #[test]
    fn falls_back_to_best_known_format() {
        let offered = [AAC_24, OGG_VORBIS_96, OGG_VORBIS_320];
        assert_eq!(pick(&offered, FormatPreference::Flac), Some(OGG_VORBIS_320));
        assert_eq!(pick(&[AAC_24], FormatPreference::Best), None);
        assert!(!FormatPreference::Flac.accepts("ogg"));
        assert!(FormatPreference::Best.accepts("ogg"));
    }

    #[test]
    fn both_flac_variants_get_the_flac_extension() {
        assert_eq!(extension(FLAC_FLAC), "flac");
        assert_eq!(extension(FLAC_FLAC_24BIT), "flac");
        assert_eq!(extension(OGG_VORBIS_160), "ogg");
        assert_eq!(extension(MP3_160_ENC), "mp3");
    }
}
