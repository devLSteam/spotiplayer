//! The sounds a DJ throws in. They are made here, so the app has no files for
//! them.

use std::f32::consts::PI;

use spotiplayer_core::desk::{Shot, SHOTS};

const LOUD: f32 = 0.34;

pub struct Sampler {
    rate: f32,
    /// How often each was fired so far.
    fired: Option<[u8; SHOTS.len()]>,
    /// Since when each is heard, in frames, and how long it lasts in seconds.
    since: [Option<(u32, f32)>; SHOTS.len()],
    noise: u32,
    /// Keeps the low part of the noise.
    low: f32,
}

/// The part of a second that a sound needs to come and go.
fn edges(t: f32, long: f32, come: f32, go: f32) -> f32 {
    (t / come).min((long - t) / go).clamp(0.0, 1.0)
}

fn sine(turns: f32) -> f32 {
    (turns.fract() * 2.0 * PI).sin()
}

fn saw(turns: f32) -> f32 {
    turns.fract() * 2.0 - 1.0
}

impl Sampler {
    pub fn new(rate: f32) -> Self {
        Self {
            rate,
            fired: None,
            since: [None; SHOTS.len()],
            noise: 0x9e37_79b9,
            low: 0.0,
        }
    }

    pub fn is_on(&self) -> bool {
        self.since.iter().any(Option::is_some)
    }

    /// Starts what was fired since the last time.
    pub fn look(&mut self, shots: &[u8; SHOTS.len()], beat: f32) {
        let before = self.fired.replace(*shots).unwrap_or(*shots);
        for (at, shot) in SHOTS.iter().enumerate() {
            // 0 is somebody else who begins to count.
            if shots[at] != before[at] && shots[at] != 0 {
                let long = match shot {
                    Shot::Horn => 1.3,
                    Shot::Siren => 2.4,
                    Shot::Laser => 0.5,
                    Shot::Riser => 4.0 * beat,
                    Shot::Drop => 1.8,
                };
                self.since[at] = Some((0, long));
            }
        }
    }

    pub fn next(&mut self) -> f32 {
        let mut sum = 0.0;
        for at in 0..SHOTS.len() {
            let Some((frames, long)) = self.since[at] else {
                continue;
            };
            let t = frames as f32 / self.rate;
            self.since[at] = (t < long).then_some((frames + 1, long));
            sum += self.sound(SHOTS[at], t, long);
        }
        sum * LOUD
    }

    fn sound(&mut self, shot: Shot, t: f32, long: f32) -> f32 {
        match shot {
            Shot::Horn => {
                // Twice short, once long.
                let blows = [(0.0, 0.13), (0.17, 0.13), (0.34, 0.96)];
                let blow = blows.into_iter().rfind(|(start, _)| t >= *start);
                let (start, length) = blow.unwrap_or_default();
                let loud = edges(t - start, length, 0.006, 0.05);
                let reeds = [466.0, 469.5, 587.0, 591.0, 233.0];
                let sum: f32 = reeds.iter().map(|hertz| saw(hertz * t)).sum();
                (sum * 0.55).tanh() * loud
            }
            Shot::Siren => {
                let (middle, wide, often) = (900.0, 420.0, 1.7);
                let swing = (1.0 - (2.0 * PI * often * t).cos()) / (2.0 * PI * often);
                let turns = middle * t + wide * swing;
                (sine(turns) * 2.5).tanh() * 0.8 * edges(t, long, 0.02, 0.5)
            }
            Shot::Laser => {
                let turns = 3200.0 / 9.0 * (1.0 - (-9.0 * t).exp()) + 90.0 * t;
                (sine(turns) * 3.0).tanh() * (-5.0 * t).exp() * edges(t, long, 0.002, 0.05)
            }
            Shot::Riser => {
                self.noise ^= self.noise << 13;
                self.noise ^= self.noise >> 17;
                self.noise ^= self.noise << 5;
                let noise = self.noise as f32 / u32::MAX as f32 * 2.0 - 1.0;
                let part = t / long;
                self.low += (noise - self.low) * (0.6 - 0.5 * part);
                // Three octaves up.
                let turns = 180.0 * long / 8f32.ln() * (8f32.powf(part) - 1.0);
                let sum = (noise - self.low) * 0.6 + saw(turns) * 0.35;
                sum * part * part * edges(t, long, 0.01, 0.01)
            }
            Shot::Drop => {
                let turns = 36.0 * t + 110.0 / 7.0 * (1.0 - (-7.0 * t).exp());
                (sine(turns) * 1.6).tanh() * (-1.6 * t).exp() * 1.2 * edges(t, long, 0.003, 0.3)
            }
        }
    }
}
