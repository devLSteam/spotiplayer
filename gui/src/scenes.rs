//! Pictures that are calculated anew for every frame: waves of light behind the
//! recap, and the dust that is the sound in the studio.

use std::collections::VecDeque;
use std::f32::consts::TAU;

use slint::{Color, Image, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};

/// Waves are soft, so few pixels are enough.
const WAVE_WIDTH: u32 = 160;

/// From the dark to the brightest part of a wave, at even distances.
type Shades = [[u8; 3]; 6];
const DARK: [u8; 3] = [16, 16, 18];
const SHADES: [Shades; 4] = [
    [
        DARK,
        [70, 52, 190],
        [104, 120, 255],
        [150, 215, 250],
        [104, 140, 20],
        [214, 255, 236],
    ],
    [
        DARK,
        [188, 62, 78],
        [24, 206, 96],
        [66, 130, 255],
        [160, 240, 255],
        [190, 198, 255],
    ],
    [
        DARK,
        [66, 50, 180],
        [150, 222, 246],
        [86, 128, 22],
        [255, 190, 104],
        [255, 232, 196],
    ],
    [
        DARK,
        [120, 30, 150],
        [255, 64, 120],
        [255, 142, 60],
        [255, 226, 140],
        [180, 255, 226],
    ],
];

/// How a wave runs, and in which shades.
#[derive(Clone, Copy)]
enum Form {
    /// Rings from above and below.
    Rings,
    /// Liquid along the edges.
    Flow,
    /// A stream from one corner to the other, below the text.
    Stream,
}

const CARDS: [(Form, usize); 12] = [
    (Form::Rings, 0),
    (Form::Stream, 1),
    (Form::Flow, 2),
    (Form::Rings, 3),
    (Form::Flow, 1),
    (Form::Rings, 0),
    (Form::Flow, 0),
    (Form::Stream, 3),
    (Form::Rings, 1),
    (Form::Stream, 2),
    (Form::Flow, 3),
    (Form::Rings, 2),
];

fn smooth(from: f32, to: f32, value: f32) -> f32 {
    let part = ((value - from) / (to - from)).clamp(0.0, 1.0);
    part * part * (3.0 - 2.0 * part)
}

/// How bright it is there, from 0 to 1. `x` goes from -1 to 1, and `y` from 0
/// at the top to 1.
fn light(form: Form, x: f32, y: f32, tall: f32, time: f32) -> f32 {
    match form {
        Form::Rings => {
            let ring = |from: f32| {
                let away = from * tall;
                let far = (x * 0.42).hypot(away * 1.15);
                let wave = 0.5 + 0.5 * (far * 9.5 - time * 1.6).cos();
                let fan = x / (0.55 + 0.5 * (1.0 - from));
                wave * (-far * 1.25).exp()
                    * (-fan * fan * 1.4).exp()
                    * 1.5
                    * smooth(0.36, 0.12, from)
            };
            ring(y + 0.03) + ring(1.03 - y)
        }
        Form::Flow => {
            let v = y * tall;
            let bend = 0.7 * (v * 1.3 + time * 0.5).sin() + 0.4 * (x * 2.1 - time * 0.37).cos();
            let wave = (x * 1.5 + bend * 1.6 + v * 0.9 + time * 0.3).sin();
            let edge = (2.0 * y - 1.0).abs() + 0.16 * (x * 2.4 + bend + time * 0.4).sin();
            (0.62 + 0.38 * wave) * smooth(0.56, 1.14, edge) * 1.15
        }
        Form::Stream => {
            let way = 0.9 - 0.08 * x + 0.04 * (x * 3.0 + time * 0.7).sin();
            let wide = 0.13 + 0.05 * (x * 2.2 - time * 0.5).sin();
            let below = (y - way) / wide;
            let above = (y + 0.02 + 0.05 * (x * 2.0 + time * 0.6).cos()) / 0.13;
            let ripple = 0.85 + 0.15 * (x * 4.0 - y * 9.0 + time).sin();
            ((-below * below).exp() + 0.75 * (-above * above).exp()) * ripple
        }
    }
}

/// The background of a card. `time` is in seconds, and `width` and `height`
/// only matter for their relation.
pub fn waves(card: usize, width: f32, height: f32, time: f32) -> Image {
    let (form, shades) = CARDS[card % CARDS.len()];
    let tall = (height / width.max(1.0)).clamp(0.2, 4.0);
    let rows = (WAVE_WIDTH as f32 * tall) as u32;
    // All steps between the shades, once.
    let table: Vec<Rgb8Pixel> = (0..512)
        .map(|n| {
            let at = n as f32 / 511.0 * 5.0;
            let (one, part) = ((at as usize).min(4), at.fract() + (at as usize / 5) as f32);
            let (from, to) = (SHADES[shades][one], SHADES[shades][one + 1]);
            let mix = |i: usize| {
                let (from, to) = (f32::from(from[i]), f32::from(to[i]));
                (from + (to - from) * part) as u8
            };
            Rgb8Pixel::new(mix(0), mix(1), mix(2))
        })
        .collect();
    let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(WAVE_WIDTH, rows);
    for (index, pixel) in pixels.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (index as u32 % WAVE_WIDTH, index as u32 / WAVE_WIDTH);
        let x = (x as f32 + 0.5) / WAVE_WIDTH as f32 * 2.0 - 1.0;
        let y = (y as f32 + 0.5) / rows as f32;
        let light = light(form, x, y, tall, time).clamp(0.0, 1.0);
        *pixel = table[(light * 511.0) as usize];
    }
    Image::from_rgb8(pixels)
}

fn random(seed: &mut u32) -> f32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    *seed as f32 / u32::MAX as f32
}

/// Fine grain as on film, to lay over everything.
pub fn grain() -> Image {
    const SIDE: u32 = 192;
    let mut seed = 0x2545_f491;
    let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(SIDE, SIDE);
    for pixel in pixels.make_mut_slice() {
        let value = random(&mut seed) - 0.5;
        let alpha = (value.abs() * 52.0) as u8;
        let white = if value > 0.0 { alpha } else { 0 };
        *pixel = Rgba8Pixel::new(white, white, white, alpha);
    }
    Image::from_rgba8_premultiplied(pixels)
}

/// One of many grains. Its place is on a ball with the radius 1.
struct Grain {
    x: f32,
    y: f32,
    z: f32,
    /// How far it stays behind when the ball moves, from 0 to 1.
    late: f32,
    phase: f32,
}

/// The sound: a ball of glowing dust that turns, breathes and leaves a trail.
pub struct Dust {
    grains: Vec<Grain>,
    /// When and where it was, the newest first.
    trail: VecDeque<(f32, f32, f32)>,
    time: f32,
    turned: f32,
    glow: Vec<[f32; 2]>,
}

impl Dust {
    const GRAINS: usize = 6500;
    /// Of the picture, in pixels.
    const SIDE: usize = 640;
    /// From the middle to a place with the distance 1, as a part of the side.
    /// The page needs to know it as well.
    const REACH: f32 = 0.3;
    /// In seconds.
    const TRAIL: f32 = 0.45;

    pub fn new() -> Self {
        let mut seed = 0x9e37_79b9;
        let grains = (0..Self::GRAINS).map(|_| {
            let y = random(&mut seed) * 2.0 - 1.0;
            let angle = random(&mut seed) * TAU;
            let flat = (1.0 - y * y).sqrt();
            // Most of them are close to the surface.
            let far = 1.0 - 0.45 * random(&mut seed).powi(3) + 0.12 * random(&mut seed).powi(4);
            Grain {
                x: flat * angle.cos() * far,
                y: y * far,
                z: flat * angle.sin() * far,
                late: random(&mut seed).powi(4),
                phase: random(&mut seed) * TAU,
            }
        });
        Self {
            grains: grains.collect(),
            trail: VecDeque::new(),
            time: 0.0,
            turned: 0.0,
            glow: vec![[0.0; 2]; Self::SIDE * Self::SIDE],
        }
    }

    /// The next picture, after `seconds`. The levels are from 0 to 1.
    pub fn draw(
        &mut self,
        seconds: f32,
        (x, y): (f32, f32),
        width: f32,
        [bass, middle, treble]: [f32; 3],
        color: Color,
    ) -> Image {
        self.time += seconds;
        self.turned += seconds * (0.5 + 1.4 * middle);
        self.trail.push_front((self.time, x, y));
        while self
            .trail
            .back()
            .is_some_and(|last| self.time - last.0 > Self::TRAIL)
        {
            self.trail.pop_back();
        }
        self.glow.fill([0.0; 2]);

        let side = Self::SIDE as f32;
        let size = side * (0.085 + 0.075 * width) * (1.0 + 0.28 * bass);
        let (sin, cos) = self.turned.sin_cos();
        let (lean_sin, lean_cos) = (0.45 + 0.2 * (self.time * 0.3).sin()).sin_cos();
        let time = self.time;
        let grains = std::mem::take(&mut self.grains);
        for grain in &grains {
            // Streams on the surface, some with more dust than others.
            let stream = (grain.x * 3.1 + time * 0.7).sin()
                + (grain.y * 4.3 - time * 0.5 + grain.z * 2.0).sin()
                + (grain.z * 3.7 + time * 0.4 + grain.x * 1.7).cos();
            let swell = 1.0 + 0.07 * stream + 0.1 * treble * (grain.phase + time * 9.0).sin();
            let (gx, gy, gz) = (grain.x * swell, grain.y * swell, grain.z * swell);
            let (gx, gz) = (gx * cos + gz * sin, gz * cos - gx * sin);
            let (gy, gz) = (gy * lean_cos - gz * lean_sin, gz * lean_cos + gy * lean_sin);
            let near = 1.0 / (1.0 - gz * 0.22);
            let (at_x, at_y) = self.place(grain.late * Self::TRAIL);
            let px = side * (0.5 + at_x * Self::REACH) + gx * near * size;
            let py = side * (0.5 + at_y * Self::REACH) + gy * near * size;
            let twinkle = 0.75 + 0.25 * (time * 3.0 + grain.phase).sin();
            let dense = smooth(-1.6, 2.4, stream);
            let light = (0.12 + 1.1 * dense * dense) * twinkle * (0.55 + 0.45 * gz) * near;
            let white = smooth(0.45, 1.0, light + 0.25 * bass);
            let light = light.max(0.06) * (0.85 + 0.4 * bass);
            self.dot(px, py, light, white);
            // Bright ones are larger.
            if light > 0.45 {
                for (x, y) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                    self.dot(px + x, py + y, light * 0.4, white * 0.6);
                }
            }
        }
        self.grains = grains;

        let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(Self::SIDE as u32, Self::SIDE as u32);
        for (pixel, [light, white]) in pixels.make_mut_slice().iter_mut().zip(&self.glow) {
            if *light <= 0.004 {
                continue;
            }
            // In the color of the app, and white where there is a lot.
            let strong = light.min(1.0);
            let white = (white * 0.75 + (light - 1.0).max(0.0) * 0.5).min(1.0);
            let part = |own: u8| {
                let own = f32::from(own) + (255.0 - f32::from(own)) * white;
                (own * strong) as u8
            };
            let alpha = (strong * 255.0) as u8;
            *pixel = Rgba8Pixel::new(
                part(color.red()),
                part(color.green()),
                part(color.blue()),
                alpha,
            );
        }
        Image::from_rgba8_premultiplied(pixels)
    }

    /// Where it was so many seconds ago.
    fn place(&self, ago: f32) -> (f32, f32) {
        let then = self.time - ago;
        let mut after = self.trail[0];
        for before in &self.trail {
            if before.0 <= then {
                let part = (then - before.0) / (after.0 - before.0).max(1e-4);
                let mix = |from: f32, to: f32| from + (to - from) * part.min(1.0);
                return (mix(before.1, after.1), mix(before.2, after.2));
            }
            after = *before;
        }
        (after.1, after.2)
    }

    /// Shares its light between the pixels around, so it moves smoothly.
    fn dot(&mut self, x: f32, y: f32, light: f32, white: f32) {
        let (left, top) = (x - 0.5, y - 0.5);
        if left < 0.0 || top < 0.0 {
            return;
        }
        let (column, row) = (left as usize, top as usize);
        if column + 1 >= Self::SIDE || row + 1 >= Self::SIDE {
            return;
        }
        let (right, down) = (left.fract(), top.fract());
        let parts = [
            (0, (1.0 - right) * (1.0 - down)),
            (1, right * (1.0 - down)),
            (Self::SIDE, (1.0 - right) * down),
            (Self::SIDE + 1, right * down),
        ];
        for (offset, part) in parts {
            let glow = &mut self.glow[row * Self::SIDE + column + offset];
            glow[0] += light * part * 1.7;
            glow[1] += light * white * part * 1.7;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_room_for_the_text() {
        for (form, _) in CARDS {
            for n in 0..60 {
                let time = n as f32 * 0.7;
                let at = |y: f32| light(form, 0.0, y, 2.2, time);
                assert!(at(0.45) < 0.25, "{} at {time}", at(0.45));
            }
            let most = (0..60).map(|n| light(form, 0.0, 0.99, 2.2, n as f32 * 0.7));
            assert!(most.fold(0.0, f32::max) > 0.6);
        }
    }

    #[test]
    fn dust_is_where_the_sound_is() {
        let mut dust = Dust::new();
        let mut image = Image::default();
        for _ in 0..30 {
            image = dust.draw(
                0.016,
                (1.0, 0.0),
                0.3,
                [0.5; 3],
                Color::from_rgb_u8(30, 215, 96),
            );
        }
        let pixels = image.to_rgba8_premultiplied().unwrap();
        let side = Dust::SIDE;
        let half = |right: bool| {
            let pixels = pixels.as_slice().iter().enumerate();
            let there = pixels.filter(|(index, _)| (index % side > side / 2) == right);
            there.map(|(_, pixel)| u64::from(pixel.a)).sum::<u64>()
        };
        assert!(half(true) > 100_000);
        assert!(half(false) < half(true) / 20);
        // Never outside.
        dust.draw(0.016, (9.0, -9.0), 1.0, [1.0; 3], Color::default());
    }
}
