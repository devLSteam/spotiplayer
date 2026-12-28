//! Echo, and sound that moves around the head. The ears tell where something
//! is by which one hears it first, which hears it brighter, and by how much
//! the room answers.

use std::collections::VecDeque;
use std::f32::consts::{PI, TAU};

use spotidownloader_core::studio::{Space, Way, POINTS};

use crate::equalizer::limit;
use crate::stretch::Frame;

/// How long sound takes over the radius of a head, in seconds.
const HEAD: f32 = 0.0875 / 343.0;
/// How often the place is looked at, in frames.
const STEP: usize = 32;
/// How much of the room is heard at the greatest distance.
const ROOM: f32 = 0.22;
/// Turns a minute at which an own path takes as long as drawing it.
pub const USUAL_TURNS: f32 = 7.0;

/// Combs and all-passes, tuned as in Freeverb, for 44.1 kHz.
const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const PASSES: [usize; 4] = [556, 441, 341, 225];
/// The right ear hears another room.
const SPREAD: usize = 23;

struct Line {
    samples: Vec<f32>,
    at: usize,
    /// Echoes get duller.
    dull: f32,
}

impl Line {
    fn new(length: usize) -> Self {
        Self {
            samples: vec![0.0; length.max(1)],
            at: 0,
            dull: 0.0,
        }
    }

    fn put(&mut self, sample: f32) {
        self.samples[self.at] = sample;
        self.at = (self.at + 1) % self.samples.len();
    }

    fn comb(&mut self, x: f32, back: f32) -> f32 {
        let y = self.samples[self.at];
        self.dull = y * 0.7 + self.dull * 0.3;
        self.put(x + self.dull * back);
        y
    }

    fn pass(&mut self, x: f32) -> f32 {
        let y = self.samples[self.at];
        self.put(x + y * 0.5);
        y - x
    }
}

struct Reverb {
    combs: [Vec<Line>; 2],
    passes: [Vec<Line>; 2],
}

impl Reverb {
    fn new(rate: u32) -> Self {
        let lines = |lengths: &[usize], side: usize| {
            let lengths = lengths.iter().map(|length| length + side * SPREAD);
            let scaled = lengths.map(|length| length * rate as usize / 44_100);
            scaled.map(Line::new).collect::<Vec<_>>()
        };
        Self {
            combs: [0, 1].map(|side| lines(&COMBS, side)),
            passes: [0, 1].map(|side| lines(&PASSES, side)),
        }
    }

    fn run(&mut self, frame: Frame, back: f32) -> Frame {
        // The room mixes the sides, but not all of it.
        let x = [frame.0 * 0.7 + frame.1 * 0.3, frame.1 * 0.7 + frame.0 * 0.3];
        let [left, right] = [0, 1].map(|side| {
            let combs = self.combs[side].iter_mut();
            let sum: f32 = combs.map(|comb| comb.comb(x[side] * 0.03, back)).sum();
            let passes = self.passes[side].iter_mut();
            passes.fold(sum, |x, pass| pass.pass(x))
        });
        (left, right)
    }
}

/// How one ear hears one source.
#[derive(Clone, Copy, Default)]
struct Ear {
    /// In frames.
    delay: f32,
    gain: f32,
    /// How much of the treble gets there.
    bright: f32,
}

impl Ear {
    /// `angle` is 0 in front and grows to the right; `side` is -1 or 1.
    fn hears(angle: f32, side: f32, distance: f32, rate: u32) -> Self {
        let toward = angle.sin() * side;
        let behind = (1.0 - angle.cos()) / 2.0;
        let bend = toward.abs().asin();
        let late = if toward < 0.0 {
            HEAD * (bend + toward.abs())
        } else {
            0.0
        };
        Self {
            delay: late * rate as f32,
            gain: (0.78 + 0.22 * toward) * (1.15 - 0.45 * distance),
            bright: (0.85 + 0.5 * toward) * (1.0 - 0.45 * behind),
        }
    }

    fn toward(&mut self, other: Self, part: f32) {
        self.delay += (other.delay - self.delay) * part;
        self.gain += (other.gain - self.gain) * part;
        self.bright += (other.bright - self.bright) * part;
    }
}

/// Where the sound is, moment by moment.
struct Path {
    /// In rounds.
    phase: f32,
    radius: f32,
    /// Where the finger left it.
    from: (f32, f32),
    place: (f32, f32),
}

impl Default for Path {
    fn default() -> Self {
        Self {
            phase: 0.0,
            radius: 0.7,
            from: (0.0, 0.0),
            place: (0.0, 0.0),
        }
    }
}

impl Path {
    fn walk(&mut self, space: &Space, seconds: f32) -> (f32, f32) {
        let (x, y) = (space.x, space.y);
        if space.held || self.from != (x, y) {
            // It goes on from here.
            self.from = (x, y);
            self.radius = x.hypot(y).min(1.0);
            self.phase = match space.way {
                Way::Drawn => nearest(&space.drawn, x, y),
                _ => (x.atan2(-y) / TAU).rem_euclid(1.0),
            };
        } else {
            let rounds = match space.way {
                Way::Drawn => {
                    let length = space.drawn.len().max(1) as f32 / POINTS as f32;
                    space.turns / USUAL_TURNS / length
                }
                _ => space.turns / 60.0,
            };
            self.phase = (self.phase + rounds * seconds).rem_euclid(1.0);
        }
        let angle = self.phase * TAU;
        let wanted = match space.way {
            _ if space.held => (x, y),
            Way::Circle => (self.radius * angle.sin(), -self.radius * angle.cos()),
            Way::Eight => {
                let (sin, cos) = angle.sin_cos();
                (self.radius * sin, -self.radius * 1.4 * sin * cos)
            }
            Way::Swing => {
                let x = angle.sin();
                (self.radius * x, -self.radius * 0.5 * (1.0 - x * x).sqrt())
            }
            Way::Drawn => along(&space.drawn, self.phase).unwrap_or((x, y)),
            Way::Still => (x, y),
        };
        // Quick with a finger, and soft when the path changes.
        let time = if space.held { 0.02 } else { 0.06 };
        let part = 1.0 - (-seconds / time).exp();
        self.place.0 += (wanted.0 - self.place.0) * part;
        self.place.1 += (wanted.1 - self.place.1) * part;
        self.place
    }
}

/// The place on a closed path of points.
fn along(points: &[[f32; 2]], phase: f32) -> Option<(f32, f32)> {
    let place = phase * points.len() as f32;
    let one = points.get(place as usize % points.len().max(1))?;
    let two = points[(place as usize + 1) % points.len()];
    let part = place.fract();
    let mix = |axis: usize| one[axis] + (two[axis] - one[axis]) * part;
    Some((mix(0), mix(1)))
}

fn nearest(points: &[[f32; 2]], x: f32, y: f32) -> f32 {
    let far = |point: &[f32; 2]| (point[0] - x).hypot(point[1] - y);
    let places = points.iter().enumerate();
    let best = places.min_by(|a, b| far(a.1).total_cmp(&far(b.1)));
    best.map_or(0.0, |(index, _)| index as f32 / points.len() as f32)
}

pub struct Room {
    rate: u32,
    reverb: Option<Reverb>,
    /// How much of it is heard, which changes softly.
    wet: f32,
    path: Path,
    /// Left and right, each for both ears.
    ears: [[Ear; 2]; 2],
    wanted: [[Ear; 2]; 2],
    /// What the sources gave last, the newest first.
    past: [VecDeque<f32>; 2],
    /// Bass that reaches each ear from each source.
    low: [[f32; 2]; 2],
    /// How much of the sound comes from outside of the head.
    outside: f32,
    outside_wanted: f32,
    step: usize,
}

impl Default for Room {
    fn default() -> Self {
        Self {
            rate: 0,
            reverb: None,
            wet: 0.0,
            path: Path::default(),
            ears: Default::default(),
            wanted: Default::default(),
            past: Default::default(),
            low: Default::default(),
            outside: 0.0,
            outside_wanted: 0.0,
            step: 0,
        }
    }
}

impl Room {
    pub fn place(&self) -> (f32, f32) {
        self.path.place
    }

    fn look(&mut self, space: &Space) {
        let seconds = STEP as f32 / self.rate as f32;
        let (x, y) = self.path.walk(space, seconds);
        let distance = x.hypot(y).min(1.0);
        self.outside_wanted = match space.on {
            true => (distance / 0.25).min(1.0),
            false => 0.0,
        };
        let angle = x.atan2(-y);
        for (source, ears) in self.wanted.iter_mut().enumerate() {
            let apart = (source as f32 - 0.5) * space.width * PI * 0.7;
            for (ear, wanted) in ears.iter_mut().enumerate() {
                let side = ear as f32 * 2.0 - 1.0;
                *wanted = Ear::hears(angle + apart, side, distance, self.rate);
            }
        }
        if self.outside == 0.0 {
            self.ears = self.wanted;
        }
    }

    fn around(&mut self, frame: Frame) -> Frame {
        let longest = (HEAD * 3.0 * self.rate as f32) as usize + 3;
        for (past, sample) in self.past.iter_mut().zip([frame.0, frame.1]) {
            past.push_front(sample);
            past.truncate(longest);
        }
        let smooth = 1.0 - (-TAU * 1300.0 / self.rate as f32).exp();
        let mut heard = [0.0; 2];
        for source in 0..2 {
            for (ear, heard) in heard.iter_mut().enumerate() {
                let now = &mut self.ears[source][ear];
                now.toward(self.wanted[source][ear], 0.004);
                let (whole, part) = (now.delay as usize, now.delay.fract());
                let past = &self.past[source];
                let at = |index: usize| past.get(index).copied().unwrap_or(0.0);
                let sample = at(whole) + (at(whole + 1) - at(whole)) * part;
                let low = &mut self.low[source][ear];
                *low += (sample - *low) * smooth;
                *heard += (*low + (sample - *low) * now.bright) * now.gain;
            }
        }
        // As loud as before.
        (heard[0] * 0.8, heard[1] * 0.8)
    }

    pub fn run(&mut self, frame: Frame, reverb: f32, space: &Space, rate: u32) -> Frame {
        if rate != self.rate {
            *self = Self {
                rate,
                ..Default::default()
            };
        }
        if self.step == 0 {
            if space.on || self.outside > 0.0 {
                self.look(space);
            }
            self.step = STEP;
        }
        self.step -= 1;
        let mut out = frame;
        if self.outside > 0.0 || self.outside_wanted > 0.0 {
            self.outside += (self.outside_wanted - self.outside) * 0.002;
            if self.outside < 1e-4 && self.outside_wanted == 0.0 {
                self.outside = 0.0;
                self.past = Default::default();
            }
            let around = self.around(frame);
            out.0 += (around.0 - frame.0) * self.outside;
            out.1 += (around.1 - frame.1) * self.outside;
        }
        let distance = self.path.place.0.hypot(self.path.place.1).min(1.0);
        let room = if space.on { ROOM * distance } else { 0.0 };
        let wanted = reverb.max(room);
        self.wet += (wanted - self.wet) * 0.0005;
        if wanted == 0.0 && self.wet < 1e-4 {
            self.wet = 0.0;
            self.reverb = None;
            // Without anything to do, the sound stays exactly as it was.
            return if self.outside > 0.0 { limit(out) } else { out };
        }
        let line = self.reverb.get_or_insert_with(|| Reverb::new(rate));
        // More is a larger room, too.
        let echo = line.run(out, 0.72 + 0.24 * self.wet);
        let dry = 1.0 - 0.35 * self.wet;
        limit((
            out.0 * dry + echo.0 * self.wet * 1.1,
            out.1 * dry + echo.1 * self.wet * 1.1,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 44_100;

    fn space(x: f32, y: f32) -> Space {
        Space {
            on: true,
            way: Way::Still,
            x,
            y,
            ..Default::default()
        }
    }

    fn noise(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (*seed >> 16) as f32 / 65_536.0 - 0.5
    }

    /// The energy at both ears after it has settled.
    fn loudness(space: &Space) -> (f32, f32) {
        let (mut room, mut seed, mut sum) = (Room::default(), 1, (0.0, 0.0));
        for n in 0..RATE {
            let x = noise(&mut seed);
            let (left, right) = room.run((x, x), 0.0, space, RATE);
            if n > RATE / 2 {
                sum.0 += left * left;
                sum.1 += right * right;
            }
        }
        sum
    }

    #[test]
    fn is_heard_where_it_is() {
        let (left, right) = loudness(&space(0.9, 0.0));
        assert!(right > left * 2.5, "{left} {right}");
        let (left, right) = loudness(&space(-0.9, 0.0));
        assert!(left > right * 2.5, "{left} {right}");
        let front = loudness(&space(0.0, -0.8));
        assert!((front.0 / front.1 - 1.0).abs() < 0.3, "{front:?}");
        // Duller behind.
        let back = loudness(&space(0.0, 0.8));
        assert!(back.0 < front.0 * 0.9, "{front:?} {back:?}");
        // About as loud as without it. Noise has more treble than music, and
        // so loses more.
        let off = loudness(&Space::default());
        assert!((0.3..1.6).contains(&(front.0 / off.0)), "{front:?} {off:?}");
    }

    #[test]
    fn walks_and_goes_on_from_the_finger() {
        let mut path = Path::default();
        let mut space = space(0.0, -0.5);
        space.way = Way::Circle;
        space.turns = 15.0;
        let mut walk = |space: &Space, seconds: f32| {
            let mut place = (0.0, 0.0);
            for _ in 0..(seconds * 100.0) as usize {
                place = path.walk(space, 0.01);
            }
            place
        };
        // A quarter of a round is to the right.
        let (x, y) = walk(&space, 1.0);
        assert!(x > 0.45 && y.abs() < 0.2, "{x} {y}");
        (space.x, space.y, space.held) = (-0.9, 0.0, true);
        let (x, _) = walk(&space, 1.0);
        assert!(x < -0.85, "{x}");
        space.held = false;
        let (x, y) = walk(&space, 1.0);
        assert!(x.abs() < 0.4 && y < -0.7, "{x} {y}");
        // An own path comes by its points at the pace it was drawn.
        space.way = Way::Drawn;
        space.turns = USUAL_TURNS;
        space.drawn = (0..POINTS * 2)
            .map(|n| if n < POINTS { [0.5, 0.5] } else { [-0.5, 0.5] })
            .collect();
        (space.x, space.y) = (0.5, 0.5);
        assert!(walk(&space, 0.5).0 > 0.4);
        assert!(walk(&space, 1.0).0 < -0.4);
    }

    #[test]
    fn echoes_and_falls_silent() {
        let mut room = Room::default();
        let off = Space::default();
        for _ in 0..RATE {
            room.run((0.0, 0.0), 0.8, &off, RATE);
        }
        room.run((1.0, 1.0), 0.8, &off, RATE);
        let mut energy = |count: u32, reverb: f32| {
            let mut sum = 0.0;
            for _ in 0..count {
                let (left, right) = room.run((0.0, 0.0), reverb, &off, RATE);
                assert!(left.is_finite() && left.abs() < 1.0);
                sum += left * left + right * right;
            }
            sum
        };
        let (early, late) = (energy(RATE / 2, 0.8), energy(RATE * 2, 0.8));
        assert!(early > late && late > 0.0);
        energy(RATE, 0.0);
        assert_eq!(room.run((0.3, -0.2), 0.0, &off, RATE), (0.3, -0.2));
        assert!(room.reverb.is_none());
    }
}
