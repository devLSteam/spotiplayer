//! What the user does to the sound of songs: slower, higher, with an echo or
//! circling around the head.

use serde::{Deserialize, Serialize};

pub const TEMPOS: (f32, f32) = (0.5, 1.5);
/// Semitones up or down.
pub const MOST_PITCH: f32 = 8.0;
/// Rounds per minute.
pub const MOST_TURNS: f32 = 30.0;
/// Points of an own path for each second it took to draw.
pub const POINTS: usize = 20;

/// How the sound moves around the head.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Way {
    #[default]
    Circle,
    Eight,
    /// From one ear to the other.
    Swing,
    /// As the user has drawn it.
    Drawn,
    /// Where the finger left it.
    Still,
}

impl Way {
    pub const ALL: [Self; 5] = [
        Self::Circle,
        Self::Eight,
        Self::Swing,
        Self::Drawn,
        Self::Still,
    ];
}

/// Seen from above: the head is at 0, 0 and looks to y = -1. Nothing is
/// further away than 1.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Space {
    pub on: bool,
    pub way: Way,
    pub x: f32,
    pub y: f32,
    /// Rounds per minute, to the left below 0.
    pub turns: f32,
    /// How far apart left and right are, from 0 to 1.
    pub width: f32,
    /// A round of the own path.
    pub drawn: Vec<[f32; 2]>,
    /// A finger keeps it at `x`, `y`.
    #[serde(skip)]
    pub held: bool,
}

impl Default for Space {
    fn default() -> Self {
        Self {
            on: false,
            way: Way::Circle,
            x: 0.0,
            y: -0.7,
            turns: 7.0,
            width: 0.3,
            drawn: Vec::new(),
            held: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Studio {
    pub tempo: f32,
    /// In semitones. Follows the tempo if `linked`, like on a turntable.
    pub pitch: f32,
    pub linked: bool,
    /// From 0 to 1.
    pub reverb: f32,
    pub space: Space,
    /// The background of the player moves with the music.
    pub moves: bool,
    /// The phone can be felt with every beat.
    pub beats: bool,
}

impl Default for Studio {
    fn default() -> Self {
        Self {
            tempo: 1.0,
            pitch: 0.0,
            linked: true,
            reverb: 0.0,
            space: Space::default(),
            moves: true,
            beats: false,
        }
    }
}

impl Studio {
    /// How many semitones a turntable is higher at this tempo.
    pub fn pitch_of(tempo: f32) -> f32 {
        12.0 * tempo.log2()
    }

    /// The pitch as a factor.
    pub fn factor(&self) -> f32 {
        match self.linked {
            true => self.tempo,
            false => 2f32.powf(self.pitch / 12.0),
        }
    }

    /// Whether a song sounds different from how it was made.
    pub fn is_on(&self) -> bool {
        self.tempo != 1.0 || self.factor() != 1.0 || self.reverb > 0.0 || self.space.on
    }

    /// Without anything that cannot be, as files may contain that.
    pub fn sane(mut self) -> Self {
        let fix = |value: &mut f32, least: f32, most: f32, usual: f32| {
            *value = if value.is_finite() {
                value.clamp(least, most)
            } else {
                usual
            };
        };
        fix(&mut self.tempo, TEMPOS.0, TEMPOS.1, 1.0);
        fix(&mut self.pitch, -MOST_PITCH, MOST_PITCH, 0.0);
        fix(&mut self.reverb, 0.0, 1.0, 0.0);
        let space = &mut self.space;
        fix(&mut space.x, -1.0, 1.0, 0.0);
        fix(&mut space.y, -1.0, 1.0, 0.0);
        fix(&mut space.turns, -MOST_TURNS, MOST_TURNS, 0.0);
        fix(&mut space.width, 0.0, 1.0, 0.3);
        for value in space.drawn.iter_mut().flatten() {
            fix(value, -1.0, 1.0, 0.0);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turntable_changes_both() {
        let mut studio = Studio {
            tempo: 0.5,
            ..Default::default()
        };
        assert_eq!(studio.factor(), 0.5);
        assert_eq!(Studio::pitch_of(0.5), -12.0);
        studio.linked = false;
        assert_eq!(studio.factor(), 1.0);
        assert!(studio.is_on() && !Studio::default().is_on());
    }

    #[test]
    fn repairs_what_cannot_be() {
        let text = r#"{"tempo":99,"reverb":-3,"space":{"x":7,"drawn":[[5,0]]}}"#;
        let studio = serde_json::from_str::<Studio>(text).unwrap().sane();
        assert_eq!((studio.tempo, studio.reverb), (TEMPOS.1, 0.0));
        assert_eq!((studio.space.x, studio.space.drawn[0][0]), (1.0, 1.0));
    }
}
