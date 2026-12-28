//! Louder or quieter in parts of the sound, with one filter for each part.

use std::f32::consts::PI;

/// The middle of each band in hertz. The first and the last reach to the end.
pub const BANDS: [u32; 6] = [60, 150, 400, 1000, 2400, 15_000];
/// The most in decibels, up and down.
pub const MOST: f32 = 12.0;

/// Decibels for each band.
pub type Gains = [f32; BANDS.len()];

#[derive(Clone, Copy, Default)]
struct Filter {
    b: [f32; 3],
    a: [f32; 2],
    /// For left and right.
    state: [[f32; 2]; 2],
}

impl Filter {
    /// After the "Audio EQ Cookbook" by Robert Bristow-Johnson.
    fn tune(&mut self, band: usize, gain: f32, rate: u32) {
        // Devices with low rates do not have the highest band.
        let frequency = (BANDS[band] as f32).min(rate as f32 * 0.45);
        let w = 2.0 * PI * frequency / rate as f32;
        let (sin, cos) = w.sin_cos();
        let level = 10f32.powf(gain / 40.0);
        let (b, a) = if band == 0 || band == BANDS.len() - 1 {
            let slope = 2.0 * level.sqrt() * sin / 2.0 * 2f32.sqrt();
            // The high shelf is the low one mirrored.
            let cos = if band == 0 { cos } else { -cos };
            let sign = if band == 0 { 1.0 } else { -1.0 };
            let (up, down) = (level + 1.0, level - 1.0);
            (
                [
                    level * (up - down * cos + slope),
                    sign * 2.0 * level * (down - up * cos),
                    level * (up - down * cos - slope),
                ],
                [
                    up + down * cos + slope,
                    sign * -2.0 * (down + up * cos),
                    up + down * cos - slope,
                ],
            )
        } else {
            let alpha = sin / 2.0;
            (
                [1.0 + alpha * level, -2.0 * cos, 1.0 - alpha * level],
                [1.0 + alpha / level, -2.0 * cos, 1.0 - alpha / level],
            )
        };
        self.b = b.map(|b| b / a[0]);
        self.a = [a[1] / a[0], a[2] / a[0]];
    }

    fn run(&mut self, channel: usize, x: f32) -> f32 {
        let state = &mut self.state[channel];
        let y = self.b[0] * x + state[0];
        state[0] = self.b[1] * x - self.a[0] * y + state[1];
        state[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

#[derive(Default)]
pub struct Equalizer {
    gains: Gains,
    rate: u32,
    filters: [Filter; BANDS.len()],
    /// Makes room for what gets louder.
    level: f32,
    on: bool,
}

impl Equalizer {
    pub fn set(&mut self, gains: Gains, rate: u32) {
        if (gains, rate) == (self.gains, self.rate) || rate == 0 {
            return;
        }
        (self.gains, self.rate) = (gains, rate);
        self.on = gains.iter().any(|gain| gain.abs() > 0.05);
        let most = gains.iter().copied().fold(0.0, f32::max);
        self.level = 10f32.powf(-most * 0.6 / 20.0);
        for (band, filter) in self.filters.iter_mut().enumerate() {
            filter.tune(band, gains[band].clamp(-MOST, MOST), rate);
        }
    }

    pub fn run(&mut self, frame: (f32, f32)) -> (f32, f32) {
        if !self.on {
            return frame;
        }
        let level = self.level;
        let mut one = |channel: usize, sample: f32| {
            let filters = self.filters.iter_mut();
            let sample = filters.fold(sample * level, |x, filter| filter.run(channel, x));
            bend(sample)
        };
        (one(0, frame.0), one(1, frame.1))
    }
}

/// Bends what is too loud instead of cutting it off.
pub fn limit((left, right): (f32, f32)) -> (f32, f32) {
    (bend(left), bend(right))
}

fn bend(sample: f32) -> f32 {
    const FROM: f32 = 0.9;
    let over = sample.abs() - FROM;
    if over <= 0.0 {
        return sample;
    }
    let room = 1.0 - FROM;
    (FROM + room * over / (over + room)).copysign(sample)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How much louder a tone gets, in decibels.
    fn gain_at(frequency: f32, gains: Gains) -> f32 {
        let mut equalizer = Equalizer::default();
        equalizer.set(gains, 44_100);
        let (mut before, mut after) = (0.0, 0.0);
        for i in 0..44_100 {
            let x = (2.0 * PI * frequency * i as f32 / 44_100.0).sin() * 0.05;
            let (y, _) = equalizer.run((x, x));
            // It takes a moment to settle.
            if i > 10_000 {
                before += x * x;
                after += y * y;
            }
        }
        10.0 * (after / before).log10() - 20.0 * equalizer.level.max(1e-6).log10()
    }

    #[test]
    fn changes_only_its_band() {
        for (band, frequency) in BANDS.iter().enumerate() {
            // Shelves reach their level beyond the middle.
            let (at, expected) = match band {
                0 => (20.0, 6.0),
                5 => (20_500.0, 6.0),
                _ => (*frequency as f32, 6.0),
            };
            let mut gains = Gains::default();
            gains[band] = 6.0;
            let heard = gain_at(at, gains);
            assert!((heard - expected).abs() < 1.2, "{frequency}: {heard}");
            let far = if band < 3 { 9000.0 } else { 40.0 };
            let other = gain_at(far, gains);
            assert!(other.abs() < 0.8, "{frequency}: {other} at {far}");
        }
    }

    #[test]
    fn leaves_the_sound_alone_when_flat_and_never_clips() {
        let mut equalizer = Equalizer::default();
        equalizer.set(Gains::default(), 48_000);
        assert_eq!(equalizer.run((0.3, -0.7)), (0.3, -0.7));
        equalizer.set([MOST; 6], 48_000);
        for i in 0..2000 {
            let x = if i % 100 < 50 { 1.0 } else { -1.0 };
            let (left, right) = equalizer.run((x, -x));
            assert!(left.abs() <= 1.0 && right.abs() <= 1.0);
        }
    }
}
