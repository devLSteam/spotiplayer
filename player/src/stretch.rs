//! Changes how fast the sound is and how high, each on its own. For the speed,
//! short pieces of the sound are put together closer or wider, where they fit
//! best. For the pitch, it is read faster or slower.

use std::f32::consts::PI;

/// How long a piece is, how much two of them overlap and how far to look for
/// a good place, in milliseconds.
type Pieces = (usize, usize, usize);
const SPEECH: Pieces = (40, 10, 12);
/// Longer ones, so that the bass stays whole.
const MUSIC: Pieces = (82, 14, 14);

pub type Frame = (f32, f32);

pub struct Stretch {
    speed: f32,
    pitch: f32,
    pieces: Pieces,
    rate: u32,
    /// What was not used yet.
    input: Vec<Frame>,
    /// A piece that is done, and how much of it was handed out.
    ready: Vec<Frame>,
    given: usize,
    /// What came after the last piece, to go over into the next.
    tail: Vec<Frame>,
    /// Part of a frame that was not skipped yet.
    rest: f32,
    reader: Reader,
}

impl Default for Stretch {
    fn default() -> Self {
        Self {
            speed: 1.0,
            pitch: 1.0,
            pieces: SPEECH,
            rate: 0,
            input: Vec::new(),
            ready: Vec::new(),
            given: 0,
            tail: Vec::new(),
            rest: 0.0,
            reader: Reader::default(),
        }
    }
}

impl Stretch {
    /// Both are factors; 1 changes nothing.
    pub fn set(&mut self, speed: f32, pitch: f32, music: bool) {
        (self.speed, self.pitch) = (speed, pitch);
        self.pieces = if music { MUSIC } else { SPEECH };
    }

    pub fn set_rate(&mut self, rate: u32) {
        if rate != self.rate {
            self.clear();
            self.rate = rate;
        }
    }

    pub fn clear(&mut self) {
        self.input.clear();
        self.ready.clear();
        self.given = 0;
        self.tail.clear();
        self.rest = 0.0;
        self.reader = Reader::default();
    }

    /// Frames that were taken but not heard yet.
    pub fn waiting(&self) -> usize {
        let ready = (self.ready.len() - self.given) as f32;
        self.input.len() + (ready * self.pieces_speed()) as usize
    }

    /// How much faster the pieces have to get, as reading changes it, too.
    fn pieces_speed(&self) -> f32 {
        let speed = self.speed / self.pitch;
        if (speed - 1.0).abs() < 1e-3 {
            1.0
        } else {
            speed
        }
    }

    /// The next frame, made from as many of the source as it takes.
    pub fn next(&mut self, source: &mut impl FnMut() -> Option<Frame>) -> Option<Frame> {
        // Once in use it stays, as it is a little late and a jump would click.
        if self.pitch == 1.0 && !self.reader.used {
            let frame = self.piece(source)?;
            self.reader.put(frame);
            return Some(frame);
        }
        let mut reader = std::mem::take(&mut self.reader);
        let frame = reader.next(self.pitch, || self.piece(source));
        self.reader = reader;
        frame
    }

    /// What it holds back, to go on without it. Only at the usual speed.
    pub fn finish(&mut self) -> Vec<Frame> {
        let mut rest = Vec::new();
        if self.reader.used {
            let (first, last) = (self.reader.first, &self.reader.last);
            let next = TAPS / 2 + self.reader.place.round() as usize - 1;
            rest.extend((next..TAPS).map(|tap| last[(first + tap) % TAPS]));
        }
        while let Some(frame) = self.piece(&mut || None) {
            rest.push(frame);
        }
        self.clear();
        rest
    }

    fn piece(&mut self, source: &mut impl FnMut() -> Option<Frame>) -> Option<Frame> {
        if let Some(frame) = self.ready.get(self.given) {
            self.given += 1;
            return Some(*frame);
        }
        let speed = self.pieces_speed();
        if speed == 1.0 && self.input.is_empty() && self.tail.is_empty() {
            return source();
        }
        self.ready.clear();
        self.given = 0;
        let frames = |ms: usize| (self.rate as usize * ms / 1000).max(1);
        let (length, overlap, search) = self.pieces;
        let (length, overlap, search) = (frames(length), frames(overlap), frames(search));
        let step = length as f32 * speed;
        let needed = match speed == 1.0 {
            true => overlap + search,
            false => (length + overlap + search).max(step as usize + 1),
        };
        while self.input.len() < needed {
            match source() {
                Some(frame) => self.input.push(frame),
                None => break,
            }
        }
        if speed == 1.0 || self.input.len() < needed {
            // Back to normal, or the end: the rest as it is.
            let start = match self.input.len() >= search + self.tail.len() {
                true => best(&self.tail, &self.input, search),
                false => 0,
            };
            self.ready.extend(self.input.drain(..).skip(start));
            join(&self.tail, &mut self.ready);
            self.tail.clear();
            self.rest = 0.0;
        } else {
            let start = best(&self.tail, &self.input, search);
            let end = start + length;
            self.ready.extend_from_slice(&self.input[start..end]);
            join(&self.tail, &mut self.ready);
            self.tail.clear();
            self.tail.extend_from_slice(&self.input[end..end + overlap]);
            self.rest += step;
            let whole = self.rest as usize;
            self.rest -= whole as f32;
            self.input.drain(..whole);
        }
        self.given = 1;
        self.ready.first().copied()
    }
}

/// Goes over from the old sound into the new.
fn join(tail: &[Frame], piece: &mut [Frame]) {
    let length = tail.len().min(piece.len());
    for (index, (new, old)) in piece.iter_mut().zip(tail).enumerate() {
        let part = index as f32 / length as f32;
        new.0 = new.0 * part + old.0 * (1.0 - part);
        new.1 = new.1 * part + old.1 * (1.0 - part);
    }
}

/// Where the sound goes on most like `tail`.
fn best(tail: &[Frame], input: &[Frame], search: usize) -> usize {
    if tail.is_empty() {
        return 0;
    }
    // Every fourth frame is enough.
    let fit = |start: usize| {
        let (mut same, mut energy) = (0.0, 1e-6);
        for (old, new) in tail.iter().zip(&input[start..]).step_by(4) {
            let (a, b) = (old.0 + old.1, new.0 + new.1);
            same += a * b;
            energy += b * b;
        }
        same / f32::sqrt(energy)
    };
    let mut places = (0..search).step_by(4).map(|start| (start, fit(start)));
    let first = places.next().unwrap_or((0, 0.0));
    places
        .fold(
            first,
            |best, next| if next.1 > best.1 { next } else { best },
        )
        .0
}

const TAPS: usize = 16;
const PHASES: usize = 64;

/// Reads the sound at any speed, between the samples as well.
#[derive(Default)]
struct Reader {
    used: bool,
    last: [Frame; TAPS],
    /// Where the oldest one is.
    first: usize,
    place: f32,
    /// How each sample counts at each place, for `cutoff`.
    table: Vec<[f32; TAPS]>,
    cutoff: f32,
}

impl Reader {
    /// Cuts off what would be too high to hear and come back as noise.
    fn tune(&mut self, pitch: f32) {
        // In steps, to not do it for every move of a finger.
        let cutoff = ((0.94 / pitch.max(1.0)) * 32.0).ceil() / 32.0;
        let cutoff = cutoff.min(0.94);
        if self.cutoff == cutoff {
            return;
        }
        self.cutoff = cutoff;
        self.table.resize(PHASES + 1, [0.0; TAPS]);
        let middle = TAPS as f32 / 2.0;
        for (phase, taps) in self.table.iter_mut().enumerate() {
            let place = middle - 1.0 + phase as f32 / PHASES as f32;
            for (tap, value) in taps.iter_mut().enumerate() {
                let x = tap as f32 - place;
                let wave = if x.abs() < 1e-5 {
                    cutoff
                } else {
                    (PI * x * cutoff).sin() / (PI * x)
                };
                let window = 0.5 + 0.5 * (PI * x / middle).clamp(-PI, PI).cos();
                *value = wave * window;
            }
            let sum: f32 = taps.iter().sum();
            taps.iter_mut().for_each(|value| *value /= sum);
        }
    }

    fn put(&mut self, frame: Frame) {
        self.last[self.first] = frame;
        self.first = (self.first + 1) % TAPS;
    }

    fn next(&mut self, pitch: f32, mut source: impl FnMut() -> Option<Frame>) -> Option<Frame> {
        if !self.used {
            self.used = true;
            // Begins right after what was heard last, and looks ahead for that.
            self.place = (TAPS / 2 + 1) as f32;
        }
        self.tune(pitch);
        while self.place >= 1.0 {
            self.put(source()?);
            self.place -= 1.0;
        }
        let place = self.place * PHASES as f32;
        let (phase, part) = (place as usize, place.fract());
        let (one, two) = (&self.table[phase], &self.table[(phase + 1).min(PHASES)]);
        let mut sum = (0.0, 0.0);
        for tap in 0..TAPS {
            let frame = self.last[(self.first + tap) % TAPS];
            let count = one[tap] + (two[tap] - one[tap]) * part;
            sum.0 += frame.0 * count;
            sum.1 += frame.1 * count;
        }
        self.place += pitch;
        Some(sum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 44_100;

    /// Two seconds of a tone.
    fn tone() -> impl Iterator<Item = Frame> {
        (0..RATE * 2).map(|n| {
            let sample = (n as f32 * 220.0 * std::f32::consts::TAU / RATE as f32).sin();
            (sample, sample)
        })
    }

    fn check(out: &[f32], seconds: f32, pitch: f32, name: &str) {
        let heard = out.len() as f32 / RATE as f32;
        assert!((heard - seconds).abs() < 0.15, "{name}: {heard} s");
        let crossings = out.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0);
        let found = crossings.count() as f32 / heard;
        assert!((found - pitch).abs() < pitch * 0.03, "{name}: {found} Hz");
        // No clicks where the pieces meet.
        let jump = out.windows(2).map(|w| (w[1] - w[0]).abs());
        let jump = jump.fold(0.0, f32::max);
        assert!(jump < 0.08, "{name}: {jump}");
    }

    #[test]
    fn changes_speed_and_pitch_on_their_own() {
        for (speed, pitch) in [
            (0.5, 1.0),
            (1.0, 1.0),
            (2.0, 1.0),
            (0.8, 0.8),
            (1.25, 1.25),
            (1.0, 1.5),
            (0.7, 1.2),
        ] {
            for music in [false, true] {
                let mut stretch = Stretch::default();
                stretch.set_rate(RATE);
                stretch.set(speed, pitch, music);
                let mut tone = tone();
                let mut source = || tone.next();
                let out: Vec<f32> = std::iter::from_fn(|| stretch.next(&mut source))
                    .map(|frame| frame.0)
                    .collect();
                let name = format!("{speed} {pitch} {music}");
                check(&out, 2.0 / speed, 220.0 * pitch, &name);
            }
        }
    }

    #[test]
    fn leaves_the_sound_alone() {
        let mut stretch = Stretch::default();
        stretch.set_rate(RATE);
        let (mut one, two) = (tone(), tone());
        for frame in two {
            assert_eq!(stretch.next(&mut || one.next()), Some(frame));
        }
    }

    #[test]
    fn does_not_click_while_a_finger_moves_it() {
        let mut stretch = Stretch::default();
        stretch.set_rate(RATE);
        let mut tone = tone();
        let mut out = Vec::new();
        // Down, up again and back to normal, where the first change happens in
        // the middle of a wave.
        for step in 0..60 {
            let speed = match step {
                0..5 | 40.. => 1.0,
                _ => 0.7 + (step - 5) as f32 * 0.01,
            };
            stretch.set(speed, if step % 2 == 0 { speed } else { 1.0 }, true);
            for _ in 0..1000 {
                out.extend(stretch.next(&mut || tone.next()).map(|frame| frame.0));
            }
        }
        let jumps = out.windows(2).filter(|w| (w[1] - w[0]).abs() > 0.08);
        let jumps: Vec<_> = jumps.collect();
        assert!(jumps.is_empty(), "{jumps:?}");
    }
}
