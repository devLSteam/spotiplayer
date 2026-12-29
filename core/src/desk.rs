//! What a DJ does to the sound by hand: a filter, bass, middle and treble,
//! and effects that last as long as a finger is on them. Nothing of it is
//! kept.

use serde::{Deserialize, Serialize};

/// The most a part of the sound can be louder, as a factor.
pub const MOST: f32 = 1.5;
const USUAL_BPM: f32 = 120.0;

/// Effects that last as long as a finger is on them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pad {
    Echo,
    /// A jet that flies by.
    Flanger,
    /// Cuts the sound into pieces in time.
    Gate,
    /// Like an old game console.
    Crush,
    /// Repeats the last part, as long as [`Desk::beats`] says.
    Loop,
    Reverse,
    /// Throws the record back.
    Spin,
    /// Like a hand on the record.
    Brake,
}

pub const PADS: usize = 8;

/// Sounds that are thrown in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shot {
    Horn,
    Siren,
    Laser,
    /// Gets louder for four beats.
    Riser,
    Drop,
}

pub const SHOTS: [Shot; 5] = [
    Shot::Horn,
    Shot::Siren,
    Shot::Laser,
    Shot::Riser,
    Shot::Drop,
];

/// How long a loop can be, in beats.
pub const BEATS: [f32; 6] = [0.125, 0.25, 0.5, 1.0, 2.0, 4.0];

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Desk {
    /// Below 0 it takes away the treble, above 0 the bass, up to 1.
    pub filter: f32,
    /// How much the filter whistles, up to 1.
    pub sharp: f32,
    /// How loud bass, middle and treble are, as factors. 0 is silent.
    pub parts: [f32; 3],
    /// Those of [`Pad`] that are held.
    pub pads: [bool; PADS],
    /// Of loops, in beats.
    pub beats: f32,
    /// Counts how often each of [`SHOTS`] was fired.
    pub shots: [u8; SHOTS.len()],
    /// A hand is on the record, and moved it so many seconds since then.
    pub hand: Option<f32>,
    /// Of the song, for effects in time. 0 if nobody knows.
    pub bpm: f32,
    /// Somebody is at it, so the last seconds have to be remembered.
    pub armed: bool,
}

impl Default for Desk {
    fn default() -> Self {
        Self {
            filter: 0.0,
            sharp: 0.0,
            parts: [1.0; 3],
            pads: [false; PADS],
            beats: 0.5,
            shots: [0; SHOTS.len()],
            hand: None,
            bpm: 0.0,
            armed: false,
        }
    }
}

impl Desk {
    /// Whatever came over the network can be played.
    pub fn sane(mut self) -> Self {
        let within = |value: f32, least: f32, most: f32, usual: f32| match value.is_finite() {
            true => value.clamp(least, most),
            false => usual,
        };
        self.filter = within(self.filter, -1.0, 1.0, 0.0);
        self.sharp = within(self.sharp, 0.0, 1.0, 0.0);
        self.parts = self.parts.map(|part| within(part, 0.0, MOST, 1.0));
        self.beats = within(self.beats, BEATS[0], BEATS[BEATS.len() - 1], 0.5);
        self.hand = self.hand.map(|hand| within(hand, -600.0, 600.0, 0.0));
        self.bpm = within(self.bpm, 0.0, 400.0, 0.0);
        self
    }

    pub fn holds(&self, pad: Pad) -> bool {
        self.pads[pad as usize]
    }

    /// Everything of which no change may get lost.
    pub fn touched(&self) -> impl PartialEq {
        (self.pads, self.shots, self.hand.is_some(), self.beats)
    }

    /// Whether the sound is changed at all.
    pub fn is_on(&self) -> bool {
        let usual = Self {
            sharp: self.sharp,
            beats: self.beats,
            shots: self.shots,
            bpm: self.bpm,
            armed: self.armed,
            ..Default::default()
        };
        *self != usual
    }

    /// In seconds.
    pub fn beat(&self) -> f32 {
        let mut bpm = if self.bpm < 1.0 { USUAL_BPM } else { self.bpm };
        while bpm < 80.0 {
            bpm *= 2.0;
        }
        while bpm > 180.0 {
            bpm /= 2.0;
        }
        60.0 / bpm
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_sense_of_everything() {
        let odd = Desk {
            filter: f32::NAN,
            parts: [-1.0, 9.0, f32::INFINITY],
            bpm: -3.0,
            ..Default::default()
        };
        let sane = odd.sane();
        assert_eq!((sane.filter, sane.parts), (0.0, [0.0, MOST, 1.0]));
        assert_eq!(sane.beat(), 0.5);
        let slow = Desk {
            bpm: 60.0,
            ..Default::default()
        };
        assert!(!slow.is_on());
        assert_eq!(slow.beat(), 0.5);
    }
}
