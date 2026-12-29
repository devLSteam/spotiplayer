//! Carries out what a DJ does by hand, right before the sound is heard, so
//! that it follows the fingers.

use std::f32::consts::{FRAC_1_SQRT_2, PI};

use spotiplayer_core::desk::{Desk, Pad};

use crate::shots::Sampler;
use crate::stretch::Frame;

/// Where bass and treble end, in hertz.
const SPLITS: [f32; 2] = [250.0, 2500.0];
/// The filter does nothing this close to the middle.
const REST: f32 = 0.02;
/// How much of an echo comes back.
const BACK: f32 = 0.55;
/// How long the record needs to stop, in seconds.
const STOP: f32 = 0.9;
/// What is remembered of the sound, in seconds.
const PAST: f32 = 8.0;
/// How fast the record goes back when it is thrown.
const THROWN: f32 = 5.0;
/// The slowest and the fastest that a flanger is late, in seconds, and how
/// many beats it needs for one round.
const FLANGED: (f32, f32) = (0.0005, 0.007);
const ROUND: f32 = 8.0;
/// Below this nobody hears an echo.
const SILENT: f32 = 1e-4;

/// Zero-delay filter after Andrew Simper, for both sides.
#[derive(Clone, Copy, Default)]
struct Svf {
    g: f32,
    k: f32,
    state: [[f32; 2]; 2],
}

impl Svf {
    fn tune(&mut self, frequency: f32, damping: f32, rate: f32) {
        self.g = (PI * (frequency / rate).min(0.45)).tan();
        self.k = damping;
    }

    /// The low and the high part.
    fn run(&mut self, side: usize, x: f32) -> (f32, f32) {
        let [one, two] = &mut self.state[side];
        let a1 = 1.0 / (1.0 + self.g * (self.g + self.k));
        let v3 = x - *two;
        let band = a1 * (*one + self.g * v3);
        let low = *two + self.g * band;
        (*one, *two) = (2.0 * band - *one, 2.0 * low - *two);
        (low, x - self.k * band - low)
    }
}

/// Splits so that both parts together are as loud as before (Linkwitz-Riley).
#[derive(Clone, Copy, Default)]
struct Split {
    first: Svf,
    low: Svf,
    high: Svf,
}

impl Split {
    fn new(frequency: f32, rate: f32) -> Self {
        let mut one = Svf::default();
        one.tune(frequency, 2.0 * FRAC_1_SQRT_2, rate);
        Self {
            first: one,
            low: one,
            high: one,
        }
    }

    fn run(&mut self, side: usize, x: f32) -> (f32, f32) {
        let (low, high) = self.first.run(side, x);
        (self.low.run(side, low).0, self.high.run(side, high).1)
    }
}

/// Frames in a ring.
#[derive(Default)]
struct Ring {
    frames: Vec<Frame>,
    at: usize,
}

impl Ring {
    fn new(length: usize) -> Self {
        Self {
            frames: vec![(0.0, 0.0); length.max(2)],
            at: 0,
        }
    }

    fn put(&mut self, frame: Frame) {
        self.frames[self.at] = frame;
        self.at = (self.at + 1) % self.frames.len();
    }

    /// `late` frames ago; 1 is the last one.
    fn past(&self, late: f32) -> Frame {
        let length = self.frames.len();
        let late = late.clamp(1.0, (length - 2) as f32);
        let whole = late as usize;
        let at = |late: usize| self.frames[(self.at + length - late) % length];
        let (one, two, part) = (at(whole), at(whole + 1), late.fract());
        (
            one.0 + (two.0 - one.0) * part,
            one.1 + (two.1 - one.1) * part,
        )
    }
}

/// What the hand on the record does.
#[derive(Clone, Copy, PartialEq)]
enum Grip {
    Free,
    Scratch,
    Reverse,
    Spin,
    Brake,
}

impl Grip {
    fn of(desk: &Desk) -> Self {
        let pads = [
            (Pad::Reverse, Self::Reverse),
            (Pad::Spin, Self::Spin),
            (Pad::Brake, Self::Brake),
        ];
        if desk.hand.is_some() {
            return Self::Scratch;
        }
        let held = pads.into_iter().find(|(pad, _)| desk.holds(*pad));
        held.map_or(Self::Free, |(_, grip)| grip)
    }
}

/// Follows a hand whose place is only known now and then.
#[derive(Default)]
struct Hand {
    /// Where it was last said to be, in frames, and how long ago.
    wanted: f32,
    since: f32,
    /// How often its place is known.
    every: f32,
    place: [f32; 2],
}

impl Hand {
    /// How far the record moved with this frame.
    fn follow(&mut self, wanted: f32, rate: f32) -> f32 {
        self.since += 1.0;
        if wanted != self.wanted {
            self.every += (self.since.min(0.1 * rate) - self.every) * 0.3;
            (self.wanted, self.since) = (wanted, 0.0);
        }
        // Slow enough not to jump from one place to the next.
        let soft = 1.0 / (self.every * 0.7).clamp(0.008 * rate, 0.06 * rate);
        let before = self.place[1];
        self.place[0] += (self.wanted - self.place[0]) * soft;
        self.place[1] += (self.place[0] - self.place[1]) * soft;
        self.place[1] - before
    }
}

fn mix(from: Frame, to: Frame, part: f32) -> Frame {
    (
        from.0 + (to.0 - from.0) * part,
        from.1 + (to.1 - from.1) * part,
    )
}

pub struct Deck {
    rate: f32,
    splits: [Split; 2],
    parts: [f32; 3],
    /// How much of the split sound is heard instead of the untouched one.
    split: f32,
    filter: Svf,
    place: f32,
    filtered: f32,
    past: Ring,
    echoes: Ring,
    echo: f32,
    /// How loud the echo still is.
    rings: f32,
    /// How far the record is behind, and how fast it turns.
    late: f32,
    turns: f32,
    grip: Grip,
    hand: Hand,
    /// How much of the record under the hand is heard.
    gripped: f32,
    /// How loud that is, as a record makes no sound while it stands still.
    moved: f32,
    /// Closes for a moment where two parts do not fit together.
    seam: f32,
    /// Where in the repeated part, and how long that is.
    again: Option<(usize, usize)>,
    looped: f32,
    comb: Ring,
    flanged: f32,
    round: f32,
    gated: f32,
    gate: f32,
    beat: f32,
    crushed: f32,
    held: (Frame, f32),
    sampler: Sampler,
}

impl Deck {
    pub fn new(rate: u32) -> Self {
        let rate = rate as f32;
        Self {
            rate,
            splits: SPLITS.map(|split| Split::new(split, rate)),
            parts: [1.0; 3],
            split: 0.0,
            filter: Svf::default(),
            place: 0.0,
            filtered: 0.0,
            past: Ring::new((rate * PAST) as usize),
            echoes: Ring::new((rate * 1.0) as usize),
            echo: 0.0,
            rings: 0.0,
            late: 1.0,
            turns: 1.0,
            grip: Grip::Free,
            hand: Hand::default(),
            gripped: 0.0,
            moved: 0.0,
            seam: 1.0,
            again: None,
            looped: 0.0,
            comb: Ring::new((rate * 0.01) as usize),
            flanged: 0.0,
            round: 0.0,
            gated: 0.0,
            gate: 1.0,
            beat: 0.0,
            crushed: 0.0,
            held: ((0.0, 0.0), 0.0),
            sampler: Sampler::new(rate),
        }
    }

    /// There is something to hear even if no music comes.
    pub fn rings(&self) -> bool {
        self.rings > SILENT || self.sampler.is_on()
    }

    /// Everything is as if this was not there.
    pub fn is_idle(&self) -> bool {
        let shown = [self.split, self.filtered, self.echo];
        let more = [
            self.gripped,
            self.looped,
            self.flanged,
            self.gated,
            self.crushed,
        ];
        !self.rings() && shown.iter().chain(&more).all(|part| *part < SILENT)
    }

    fn part(&mut self, frame: Frame, wanted: [f32; 3], soft: f32) -> Frame {
        let on = wanted.iter().any(|part| (part - 1.0).abs() > 0.01);
        for (part, wanted) in self.parts.iter_mut().zip(wanted) {
            *part += (wanted - *part) * soft;
        }
        self.split += (f32::from(on) - self.split) * soft;
        if !on && self.split < SILENT {
            self.split = 0.0;
            return frame;
        }
        let mut one = |side: usize, x: f32| {
            let (low, rest) = self.splits[0].run(side, x);
            let (middle, high) = self.splits[1].run(side, rest);
            low * self.parts[0] + middle * self.parts[1] + high * self.parts[2]
        };
        let parted = (one(0, frame.0), one(1, frame.1));
        mix(frame, parted, self.split)
    }

    fn sweep(&mut self, frame: Frame, wanted: f32, sharp: f32, soft: f32) -> Frame {
        self.place += (wanted - self.place) * soft;
        let on = wanted.abs() > REST;
        self.filtered += (f32::from(on) - self.filtered) * soft;
        if !on && self.filtered < SILENT {
            self.filtered = 0.0;
            return frame;
        }
        // Even steps for the ear, from open to nearly closed.
        let far = self.place.abs();
        let frequency = match self.place < 0.0 {
            true => 18_000.0 * (140.0f32 / 18_000.0).powf(far),
            false => 25.0 * (5000.0f32 / 25.0).powf(far),
        };
        self.filter.tune(frequency, 0.75 - 0.6 * sharp, self.rate);
        let [left, right] = [frame.0, frame.1];
        let (left, right) = (self.filter.run(0, left), self.filter.run(1, right));
        let swept = match self.place < 0.0 {
            true => (left.0, right.0),
            false => (left.1, right.1),
        };
        mix(frame, swept, self.filtered)
    }

    fn repeat(&mut self, frame: Frame, desk: &Desk, soft: f32) -> Frame {
        let held = desk.holds(Pad::Loop);
        let length = (desk.beat() * desk.beats * self.rate) as usize;
        let length = length.clamp(64, self.past.frames.len() / 2 - 1);
        if held && self.again.is_none() {
            self.again = Some((0, length));
        }
        self.looped += (f32::from(held) - self.looped) * soft;
        if !held && self.looped < 0.01 {
            (self.again, self.looped) = (None, 0.0);
        }
        let Some((at, long)) = &mut self.again else {
            self.past.put(frame);
            return frame;
        };
        if held && *long != length {
            (*at, *long) = (*at % length, length);
            self.seam = 0.0;
        }
        let (place, length) = (*at, *long);
        *at = (place + 1) % length;
        // The end goes over into the start, so that it does not click.
        const SEAM: usize = 200;
        let mut again = self.past.past((length - place) as f32);
        if place + SEAM > length && length > SEAM {
            let part = (place + SEAM - length) as f32 / SEAM as f32;
            let start = self.past.past((2 * length - place) as f32);
            again = mix(again, start, part);
        }
        mix(frame, again, self.looped)
    }

    /// Everything that a hand does to the record. The song goes on below it,
    /// and is heard again where it would be by then.
    fn grip(&mut self, frame: Frame, desk: &Desk, soft: f32) -> Frame {
        let grip = Grip::of(desk);
        let on = grip != Grip::Free;
        if on && grip != self.grip {
            if self.grip == Grip::Free && self.gripped < 0.01 {
                self.late = 1.0;
            }
            self.hand = Hand::default();
            self.turns = if grip == Grip::Spin { -THROWN } else { 1.0 };
        }
        self.grip = grip;
        self.gripped += (f32::from(on) - self.gripped) * soft;
        if !on && self.gripped < 0.01 {
            (self.late, self.gripped, self.moved) = (1.0, 0.0, 0.0);
            return frame;
        }
        let stop = 1.0 / (STOP * self.rate);
        match grip {
            Grip::Scratch => {
                let wanted = desk.hand.unwrap_or_default() * self.rate;
                self.turns = self.hand.follow(wanted, self.rate);
            }
            Grip::Reverse => self.turns = -1.0,
            Grip::Spin => self.turns = (self.turns + THROWN * stop).min(0.0),
            Grip::Brake => self.turns = (self.turns - stop).max(0.0),
            Grip::Free => {}
        }
        // Nothing new is remembered while a part is repeated.
        let goes_on = if self.again.is_some() { 0.0 } else { 1.0 };
        let late = self.late + goes_on - self.turns;
        let most = (self.past.frames.len() - 4) as f32;
        if late > most && grip == Grip::Reverse {
            (self.late, self.seam) = (1.0, 0.0);
        } else {
            self.late = late.clamp(1.0, most);
        }
        let loud = (self.turns.abs() * 6.0).min(1.0);
        self.moved += (loud - self.moved) * soft;
        let heard = self.past.past(self.late);
        mix(
            frame,
            (heard.0 * self.moved, heard.1 * self.moved),
            self.gripped,
        )
    }

    fn flange(&mut self, frame: Frame, desk: &Desk, soft: f32) -> Frame {
        let on = desk.holds(Pad::Flanger);
        self.flanged += (f32::from(on) - self.flanged) * soft;
        if !on && self.flanged < SILENT {
            (self.flanged, self.round) = (0.0, 0.0);
            return frame;
        }
        self.round = (self.round + 1.0 / (ROUND * desk.beat() * self.rate)).fract();
        // From far to near and back.
        let part = 0.5 + 0.5 * (self.round * 2.0 * PI).cos();
        let late = FLANGED.0 + (FLANGED.1 - FLANGED.0) * part * part;
        let back = self.comb.past(late * self.rate);
        self.comb
            .put((frame.0 + back.0 * 0.6, frame.1 + back.1 * 0.6));
        let both = ((frame.0 + back.0) * 0.7, (frame.1 + back.1) * 0.7);
        mix(frame, both, self.flanged)
    }

    fn cut(&mut self, frame: Frame, desk: &Desk, soft: f32) -> Frame {
        let on = desk.holds(Pad::Gate);
        self.gated += (f32::from(on) - self.gated) * soft;
        if !on && self.gated < SILENT {
            (self.gated, self.gate, self.beat) = (0.0, 1.0, 0.0);
            return frame;
        }
        let long = desk.beat() * desk.beats.min(2.0) / 2.0 * self.rate;
        self.beat = (self.beat + 1.0 / long).fract();
        let open = f32::from(self.beat < 0.5);
        self.gate += (open - self.gate) * soft * 4.0;
        let loud = 1.0 + (self.gate - 1.0) * self.gated;
        (frame.0 * loud, frame.1 * loud)
    }

    fn crush(&mut self, frame: Frame, desk: &Desk, soft: f32) -> Frame {
        let on = desk.holds(Pad::Crush);
        self.crushed += (f32::from(on) - self.crushed) * soft;
        if !on && self.crushed < SILENT {
            self.crushed = 0.0;
            return frame;
        }
        self.held.1 += 5500.0 / self.rate;
        if self.held.1 >= 1.0 {
            let step = |x: f32| (x * 24.0).round() / 24.0;
            self.held = ((step(frame.0), step(frame.1)), self.held.1.fract());
        }
        mix(frame, self.held.0, self.crushed)
    }

    fn answer(&mut self, frame: Frame, desk: &Desk, soft: f32) -> Frame {
        let on = desk.holds(Pad::Echo);
        self.echo += (f32::from(on) - self.echo) * soft;
        if !on && self.echo < SILENT && self.rings <= SILENT {
            (self.echo, self.rings) = (0.0, 0.0);
            return frame;
        }
        let late = (desk.beat() * 0.75 * self.rate).min(self.echoes.frames.len() as f32 - 2.0);
        let back = self.echoes.past(late);
        // From side to side.
        self.echoes.put((
            frame.0 * self.echo + back.1 * BACK,
            frame.1 * self.echo + back.0 * BACK,
        ));
        let loud = back.0.abs().max(back.1.abs()).max(self.echo);
        self.rings = loud.max(self.rings * (1.0 - 0.5 / self.rate));
        (frame.0 + back.0 * 0.7, frame.1 + back.1 * 0.7)
    }

    pub fn run(&mut self, frame: Frame, desk: &Desk) -> Frame {
        // About 8 ms.
        let soft = 1.0 - (-1.0 / (0.008 * self.rate)).exp();
        self.sampler.look(&desk.shots, desk.beat());
        let frame = self.repeat(frame, desk, soft);
        let frame = self.grip(frame, desk, soft);
        self.seam += (1.0 - self.seam) * soft;
        let frame = match self.seam < 0.999 {
            true => (frame.0 * self.seam, frame.1 * self.seam),
            false => frame,
        };
        let frame = self.crush(frame, desk, soft);
        let frame = self.cut(frame, desk, soft);
        let frame = self.flange(frame, desk, soft);
        let frame = self.part(frame, desk.parts, soft);
        let frame = self.sweep(frame, desk.filter, desk.sharp, soft);
        let frame = self.answer(frame, desk, soft);
        let shot = self.sampler.next();
        (frame.0 + shot, frame.1 + shot)
    }
}

#[cfg(test)]
mod tests {
    use spotiplayer_core::desk::SHOTS;

    use super::*;

    const RATE: u32 = 44_100;

    fn tone(hertz: f32, n: usize) -> Frame {
        let x = (n as f32 * hertz * 2.0 * PI / RATE as f32).sin() * 0.5;
        (x, x)
    }

    /// How loud a tone is after a while, compared with before.
    fn loud(desk: &Desk, hertz: f32) -> f32 {
        let mut deck = Deck::new(RATE);
        let out = (0..RATE as usize).map(|n| deck.run(tone(hertz, n), desk).0);
        let out: Vec<f32> = out.skip(RATE as usize / 2).collect();
        let sum: f32 = out.iter().map(|x| x * x).sum();
        (sum / out.len() as f32).sqrt() / 0.5 * 2f32.sqrt()
    }

    #[test]
    fn leaves_the_sound_alone() {
        let mut deck = Deck::new(RATE);
        for n in 0..5000 {
            assert_eq!(deck.run(tone(440.0, n), &Desk::default()), tone(440.0, n));
        }
        assert!(deck.is_idle());
    }

    #[test]
    fn takes_parts_away() {
        let without = |part: usize| {
            let mut desk = Desk::default();
            desk.parts[part] = 0.0;
            desk
        };
        for (part, hertz) in [60.0, 800.0, 9000.0].into_iter().enumerate() {
            assert!(loud(&without(part), hertz) < 0.12, "{part}");
            for other in (0..3).filter(|other| *other != part) {
                let kept = loud(&without(other), hertz);
                assert!((0.85..1.15).contains(&kept), "{part} {other} {kept}");
            }
        }
    }

    #[test]
    fn sweeps() {
        let at = |filter: f32| Desk {
            filter,
            ..Default::default()
        };
        assert!(loud(&at(-0.8), 5000.0) < 0.05);
        assert!(loud(&at(-0.8), 80.0) > 0.9);
        assert!(loud(&at(0.8), 80.0) < 0.05);
        assert!(loud(&at(0.8), 9000.0) > 0.9);
    }

    fn with(pad: Pad) -> Desk {
        let mut desk = Desk::default();
        desk.pads[pad as usize] = true;
        desk
    }

    #[test]
    fn echoes_for_a_while() {
        let mut deck = Deck::new(RATE);
        (0..RATE as usize / 2).for_each(|n| {
            deck.run(tone(440.0, n), &with(Pad::Echo));
        });
        let desk = Desk::default();
        let silence = |deck: &mut Deck, frames: usize| {
            let heard = (0..frames).map(|_| deck.run((0.0, 0.0), &desk).0.abs());
            heard.fold(0.0, f32::max)
        };
        assert!(silence(&mut deck, RATE as usize / 2) > 0.1);
        silence(&mut deck, 30 * RATE as usize);
        assert!(deck.is_idle());
    }

    /// Holds the desk from the second to the third second. Returns what was
    /// heard then, and the furthest jump between two frames.
    fn held(deck: &mut Deck, desk: impl Fn(usize) -> Desk) -> (Vec<f32>, f32) {
        let second = RATE as usize;
        let (mut last, mut most) = (0.0, 0f32);
        let mut heard = Vec::new();
        for n in 0..5 * second {
            let during = (2 * second..3 * second).contains(&n);
            let desk = match during {
                true => desk(n - 2 * second),
                false => Desk::default(),
            };
            let (x, _) = deck.run(tone(220.0, n), &desk);
            most = most.max((x - last).abs());
            last = x;
            if during {
                heard.push(x);
            }
        }
        assert!(deck.is_idle());
        assert_eq!(last, tone(220.0, 5 * second - 1).0);
        (heard, most)
    }

    #[test]
    fn effects_come_and_go_without_a_click() {
        // The tone itself moves by 0.016 a frame.
        let pads = [
            (Pad::Loop, 0.04),
            (Pad::Reverse, 0.04),
            (Pad::Brake, 0.04),
            (Pad::Spin, 0.12),
            (Pad::Flanger, 0.05),
        ];
        for (pad, limit) in pads {
            let (heard, most) = held(&mut Deck::new(RATE), |_| with(pad));
            assert!(most < limit, "{pad:?} {most}");
            if matches!(pad, Pad::Brake | Pad::Spin) {
                assert!(heard.last().unwrap().abs() < 0.01, "{pad:?}");
            }
        }
    }

    #[test]
    fn loops_change_their_length() {
        let (_, most) = held(&mut Deck::new(RATE), |n| Desk {
            beats: spotiplayer_core::desk::BEATS[5 - n * 6 / RATE as usize],
            ..with(Pad::Loop)
        });
        // It is closed at once, which is much shorter than a click.
        assert!(most < 0.6, "{most}");
    }

    #[test]
    fn cuts_in_time() {
        let (heard, _) = held(&mut Deck::new(RATE), |_| with(Pad::Gate));
        let silent = heard.iter().filter(|x| x.abs() < 0.005).count();
        let part = silent as f32 / heard.len() as f32;
        assert!((0.3..0.6).contains(&part), "{part}");
    }

    #[test]
    fn scratches() {
        // A hand that is only seen 20 times a second, and rubs.
        let rub = |n: usize| {
            let step = n / (RATE as usize / 20) * (RATE as usize / 20);
            let at = step as f32 / RATE as f32;
            Desk {
                hand: Some(-0.15 * (1.0 - (at * 2.0 * PI * 2.0).cos())),
                ..Default::default()
            }
        };
        let (heard, most) = held(&mut Deck::new(RATE), rub);
        assert!(most < 0.1, "{most}");
        assert!(heard.iter().any(|x| x.abs() > 0.3));
        // A hand that holds still stops the sound.
        let still = |_| Desk {
            hand: Some(0.0),
            ..Default::default()
        };
        let (heard, _) = held(&mut Deck::new(RATE), still);
        assert!(heard[RATE as usize / 4..].iter().all(|x| x.abs() < 0.01));
    }

    #[test]
    fn fires_shots_once() {
        let mut deck = Deck::new(RATE);
        let mut desk = Desk {
            armed: true,
            ..Default::default()
        };
        deck.run((0.0, 0.0), &desk);
        for shot in SHOTS {
            desk.shots[shot as usize] += 1;
            let all = (0..6 * RATE).map(|_| deck.run((0.0, 0.0), &desk).0.abs());
            let most = all.fold(0.0, f32::max);
            assert!((0.1..0.7).contains(&most), "{shot:?} {most}");
            assert!(!deck.rings());
        }
    }
}
