//! Finds out how fast a song is from its sound, for songs Spotify says
//! nothing about, and where its beats are, to mix it with another.

/// How often the loudness is looked at.
const RATE: f32 = 100.0;
/// The same to find the place of beats.
const FINE_RATE: f32 = 200.0;
/// So much is needed for an answer.
const SECONDS: usize = 40;
const SLOWEST: f32 = 60.0;
const FASTEST: f32 = 200.0;
/// Beats are easier to find in the bass, the middle or the treble.
const BANDS: usize = 3;
/// The bass carries the beat, a hi-hat is often twice as fast.
const WEIGHTS: [f32; BANDS] = [3.0, 1.0, 1.0];

/// Where the beats of a piece of music are, in seconds from its start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    /// The first beat of a bar, as far as that can be told.
    pub first: f64,
    /// From one beat to the next.
    pub beat: f64,
}

pub struct Beats {
    rate: u32,
    looks: f32,
    /// Filters and the energy since the last look.
    low: f32,
    middle: f32,
    energy: [f32; BANDS],
    frames: f32,
    before: [f32; BANDS],
    /// How much louder it got, at each look.
    rises: Vec<f32>,
}

impl Default for Beats {
    fn default() -> Self {
        Self::with(RATE)
    }
}

impl Beats {
    fn with(looks: f32) -> Self {
        Self {
            rate: 0,
            looks,
            low: 0.0,
            middle: 0.0,
            energy: [0.0; BANDS],
            frames: 0.0,
            before: [0.0; BANDS],
            rises: Vec::new(),
        }
    }

    /// Exact enough for [`Self::grid`].
    pub fn fine() -> Self {
        Self::with(FINE_RATE)
    }

    /// Takes stereo samples in their order.
    pub fn push(&mut self, samples: &[f32], rate: u32) {
        if rate != self.rate {
            *self = Self {
                rate,
                ..Self::with(self.looks)
            };
        }
        let smooth = |hertz: f32| 1.0 - (-std::f32::consts::TAU * hertz / rate as f32).exp();
        let (bass, voice) = (smooth(150.0), smooth(2500.0));
        let step = rate as f32 / self.looks;
        for [left, right] in samples.as_chunks::<2>().0 {
            let sample = (left + right) * 0.5;
            self.low += (sample - self.low) * bass;
            self.middle += (sample - self.middle) * voice;
            let bands = [self.low, self.middle - self.low, sample - self.middle];
            for (energy, band) in self.energy.iter_mut().zip(bands) {
                *energy += band * band;
            }
            self.frames += 1.0;
            if self.frames >= step {
                self.frames -= step;
                let mut rise = 0.0;
                let bands = self.energy.iter_mut().zip(&mut self.before);
                for ((energy, before), weight) in bands.zip(WEIGHTS) {
                    // As the ear hears it, and nothing in silence.
                    let loud = (std::mem::take(energy) / step * 1e4 + 1.0).ln();
                    rise += (loud - *before).max(0.0) * weight;
                    *before = loud;
                }
                self.rises.push(rise);
            }
        }
    }

    pub fn enough(&self) -> bool {
        self.rises.len() >= SECONDS * self.looks as usize
    }

    /// Beats per minute, or `None` if there is no clear beat.
    pub fn bpm(&self) -> Option<f32> {
        let count = self.rises.len();
        if count < 10 * self.looks as usize {
            return None;
        }
        let mean = self.rises.iter().sum::<f32>() / count as f32;
        let rises: Vec<f32> = self.rises.iter().map(|rise| rise - mean).collect();
        // How much the song looks like itself some time later.
        let longest = (60.0 / SLOWEST * self.looks) as usize * 4 + 2;
        let alike: Vec<f32> = (0..=longest)
            .map(|lag| {
                let pairs = rises.iter().zip(&rises[lag..]);
                pairs.map(|(a, b)| a * b).sum::<f32>() / (count - lag) as f32
            })
            .collect();
        if alike[0] <= 1e-6 {
            return None;
        }
        let at = |lag: f32| {
            let (whole, part) = (lag as usize, lag.fract());
            alike[whole] + (alike[whole + 1] - alike[whole]) * part
        };
        let score = |bpm: f32| {
            let beat = 60.0 / bpm * self.looks;
            let beats = [1.0, 2.0, 3.0, 4.0].map(|n| at(beat * n));
            // At double the tempo, every other one is weak.
            let weakest = beats.iter().copied().fold(f32::MAX, f32::min);
            let steady = beats.iter().sum::<f32>() / 8.0 + weakest / 2.0;
            // People feel most songs at around 120, not at half or double.
            let far = (bpm / 120.0).log2();
            steady * (-0.5 * (far / 0.9).powi(2)).exp()
        };
        let steps = ((FASTEST - SLOWEST) * 10.0) as usize;
        let best = (0..=steps)
            .map(|step| SLOWEST + step as f32 / 10.0)
            .map(|bpm| (bpm, score(bpm)))
            .max_by(|a, b| a.1.total_cmp(&b.1))?;
        (best.1 > alike[0] * 0.08).then_some(best.0)
    }

    /// Where the beats are if the tempo is about `bpm`. `None` unless most
    /// of them can be heard at the place they belong.
    pub fn grid(&self, bpm: f32) -> Option<Grid> {
        let looks = f64::from(self.looks);
        let count = self.rises.len();
        let about = 60.0 / f64::from(bpm) * looks;
        // The first look sees everything begin at once.
        let rises: Vec<f32> = (0..count)
            .map(|n| match n {
                0 | 1 => 0.0,
                _ => {
                    let next = self.rises.get(n + 1).copied().unwrap_or(0.0);
                    self.rises[n - 1] * 0.5 + self.rises[n] + next * 0.5
                }
            })
            .collect();
        if about < 10.0 || (count as f64) < about * 8.0 {
            return None;
        }
        let at = |place: f64| rises.get(place.round() as usize).copied().unwrap_or(0.0);
        let beats = |first: f64, beat: f64| {
            let last = ((count as f64 - 1.0 - first) / beat) as usize;
            (0..=last).map(move |n| first + n as f64 * beat)
        };
        // Spotify rounds, and what was only heard is less exact still.
        let mut best = (0.0, 0.0, about);
        let step = 1.0 / (count as f64 / about);
        let steps = (about * 0.03 / step).ceil() as i32;
        for beat in (-steps..=steps).map(|n| about + f64::from(n) * step) {
            for first in 0..beat as usize {
                let sum: f32 = beats(first as f64, beat).map(at).sum();
                let score = f64::from(sum) / (count as f64 - first as f64) * beat;
                if score > best.0 {
                    best = (score, first as f64, beat);
                }
            }
        }
        let (_, mut first, mut beat) = best;
        let mean = rises.iter().sum::<f32>() / count as f32;
        // Then a line through where the beats really are.
        let mut heard = Vec::new();
        for reach in [8i64, 6, 4] {
            heard.clear();
            for (n, place) in beats(first, beat).enumerate() {
                let around = place.round() as i64 - reach..=place.round() as i64 + reach;
                let around = around.filter(|n| (0..count as i64).contains(n));
                let peak = around.max_by(|a, b| rises[*a as usize].total_cmp(&rises[*b as usize]));
                let Some(peak) = peak.map(|peak| peak as usize) else {
                    continue;
                };
                if rises[peak] < mean * 2.5 {
                    continue;
                }
                let (mut sum, mut weight) = (0.0, 0.0);
                let near = peak.saturating_sub(2)..(peak + 3).min(count);
                for (place, rise) in near.clone().zip(&rises[near]) {
                    sum += place as f64 * f64::from(*rise);
                    weight += f64::from(*rise);
                }
                heard.push((n as f64, sum / weight));
            }
            let all = beats(first, beat).count();
            if heard.len() < 6 || heard.len() * 5 < all * 3 {
                return None;
            }
            (first, beat) = line(&heard);
        }
        let off = heard.iter().map(|(n, at)| (at - first - n * beat).powi(2));
        let off = (off.sum::<f64>() / heard.len() as f64).sqrt();
        let on_beat: f32 = beats(first.max(0.0), beat).map(at).sum();
        let on_beat = on_beat / beats(first.max(0.0), beat).count() as f32;
        if off / looks > 0.01 || on_beat < mean * 2.5 {
            return None;
        }
        while first < 0.0 {
            first += beat;
        }
        // Bars mostly begin with the strongest beat.
        let mut strength = [0.0f32; 4];
        for (n, place) in beats(first, beat).enumerate() {
            strength[n % 4] += at(place);
        }
        let loudest = strength.iter().copied().fold(0.0, f32::max);
        let bar = strength.iter().position(|s| *s >= loudest * 0.97)?;
        // A look stands for the time until it.
        Some(Grid {
            first: (first + bar as f64 * beat + 0.5) / looks,
            beat: beat / looks,
        })
    }
}

/// The start and the step of the line closest to these.
fn line(points: &[(f64, f64)]) -> (f64, f64) {
    let count = points.len() as f64;
    let mean = |of: fn(&(f64, f64)) -> f64| points.iter().map(of).sum::<f64>() / count;
    let (x, y) = (mean(|p| p.0), mean(|p| p.1));
    let rise: f64 = points.iter().map(|p| (p.0 - x) * (p.1 - y)).sum();
    let run: f64 = points.iter().map(|p| (p.0 - x).powi(2)).sum();
    let step = rise / run;
    (y - step * x, step)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A kick on each beat, a hi-hat in between and a held note.
    pub fn song(bpm: f32, seconds: f32, rate: u32) -> Vec<f32> {
        let mut noise = 1u32;
        (0..(seconds * rate as f32) as usize)
            .flat_map(|frame| {
                let time = frame as f32 / rate as f32;
                let beat = time * bpm / 60.0;
                let since = beat.fract() * 60.0 / bpm;
                let kick = (time * 60.0 * std::f32::consts::TAU).sin() * (-since * 20.0).exp();
                noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let hiss = (noise >> 16) as f32 / 32768.0 - 1.0;
                let half = (beat + 0.5).fract() * 60.0 / bpm;
                let hat = hiss * (-half * 60.0).exp();
                let note = (time * 440.0 * std::f32::consts::TAU).sin();
                let sample = kick * 0.6 + hat * 0.15 + note * 0.1;
                [sample, sample]
            })
            .collect()
    }

    #[test]
    fn finds_the_beat() {
        for bpm in [75.0, 92.0, 120.0, 128.0, 140.0, 174.0] {
            let mut beats = Beats::default();
            // In parts, as it arrives.
            for part in song(bpm, 41.0, 22_050).chunks(2048) {
                beats.push(part, 22_050);
            }
            assert!(beats.enough());
            let found = beats.bpm().unwrap();
            // Whoever hears such a fast one may as well count every other beat.
            let half = bpm > 160.0 && (found * 2.0 - bpm).abs() < 1.0;
            assert!((found - bpm).abs() < 1.0 || half, "{bpm}: {found}");
        }
    }

    #[test]
    fn says_nothing_without_a_beat() {
        let mut beats = Beats::default();
        beats.push(&vec![0.0; 44_100 * 2 * 41], 44_100);
        assert_eq!(beats.bpm(), None);
        let mut beats = Beats::default();
        let note = |frame: usize| (frame as f32 * 0.05).sin() * 0.3;
        let held: Vec<f32> = (0..44_100 * 41).flat_map(|n| [note(n); 2]).collect();
        beats.push(&held, 44_100);
        assert_eq!(beats.bpm(), None);
    }

    #[test]
    fn finds_the_place_of_the_beats() {
        for (bpm, about) in [(87.3, 87.0), (120.0, 121.0), (128.0, 128.0), (171.6, 172.0)] {
            let before = 7_000;
            let mut samples = vec![0.0; before * 2];
            samples.extend(song(bpm, 16.0, 44_100));
            let mut beats = Beats::fine();
            beats.push(&samples, 44_100);
            let grid = beats.grid(about).unwrap();
            let beat = 60.0 / f64::from(bpm);
            assert!((grid.beat - beat).abs() < 0.0004, "{bpm}: {grid:?}");
            let off = (grid.first - before as f64 / 44_100.0) / beat;
            let off = (off - off.round()) * beat;
            assert!(off.abs() < 0.006, "{bpm}: {off}");
        }
    }

    #[test]
    fn says_nothing_about_beats_that_are_not_there() {
        use rand::{Rng, SeedableRng};
        let mut random = rand::rngs::StdRng::seed_from_u64(7);
        let mut beats = Beats::fine();
        let samples: Vec<f32> = (0..44_100 * 16)
            .flat_map(|_| [random.random_range(-0.5..0.5); 2])
            .collect();
        beats.push(&samples, 44_100);
        assert_eq!(beats.grid(120.0), None);
        // Another tempo than expected.
        let mut beats = Beats::fine();
        beats.push(&song(100.0, 16.0, 44_100), 44_100);
        assert_eq!(beats.grid(131.0), None);
    }
}
