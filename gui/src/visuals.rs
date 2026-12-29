//! The pictures of the visualizer. As in MilkDrop, each one is made from the
//! last: that is zoomed, turned or stirred a little, and the sound draws new
//! shapes on it. Either flat ones in strong colors, or lines of light.

use std::f32::consts::TAU;

use spotiplayer_core::settings::VisualStyle;
use spotiplayer_player::WAVE;

use crate::glow::{Glow, Heard, GLOWS};

/// So wide are upright pictures and those for wide screens, in pixels, which
/// makes about as many of them. The screen makes them larger.
const UPRIGHT: usize = 270;
const WIDE: usize = 486;
/// From one point to the next where the movement is calculated.
const CELL: usize = 9;
/// An effect stays that long, and then goes on with the next strong beat.
const STAYS: f32 = 18.0;
const LONGEST: f32 = 26.0;
/// So long one effect turns into the next, and the colors of one song into
/// those of another. In seconds.
const TURNS: f32 = 2.2;
const FADES: f32 = 1.6;
/// And one color into that of the next beat. At once would be a flash.
const TURNED: f32 = 0.2;

const BARS: usize = 5;

type Color = [f32; 3];

/// Neighbours look good next to each other.
const PALETTES: [[u32; 5]; 6] = [
    [0xff3d8b, 0xcdf564, 0x4b17e5, 0xff6437, 0xf8e8ff],
    [0x1ed760, 0x1b1464, 0xffc8e4, 0xf037a5, 0xfff27a],
    [0xff4632, 0xffd23f, 0xaf2896, 0x6cc5ff, 0x2a0a4a],
    [0x00c2b2, 0xff7a00, 0x2b0a57, 0xff9ec8, 0xeaff6b],
    [0xc9a7ff, 0x1e3264, 0xffa42b, 0xe8115b, 0x9bf0e1],
    [0x3d5afe, 0xff8ad4, 0x0b3d2e, 0xb8ff5c, 0xff5a36],
];

/// What the sound does right now.
#[derive(Clone)]
pub struct Sound {
    /// Bass, middle and treble, each from 0 to 1.
    pub levels: [f32; 3],
    /// From -1 to 1.
    pub wave: [f32; WAVE],
}

impl Default for Sound {
    fn default() -> Self {
        Self {
            levels: [0.0; 3],
            wave: [0.0; WAVE],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Effect {
    /// A shape in the middle that sends its outlines to the edges.
    Echo,
    /// Wide ribbons in the form of the wave.
    Ribbons,
    /// A mirrored flower.
    Flower,
    /// Drops of paint that are stirred.
    Paint,
    /// Frames that fall into the distance.
    Tunnel,
    /// Round bars that push their colors up and down.
    Bars,
    /// Light on a dark ground.
    Glow(Glow),
}

const FLAT: [Effect; 6] = [
    Effect::Echo,
    Effect::Ribbons,
    Effect::Flower,
    Effect::Paint,
    Effect::Tunnel,
    Effect::Bars,
];

fn effect(style: VisualStyle, n: usize) -> Effect {
    match style {
        VisualStyle::Modern => FLAT[n % FLAT.len()],
        VisualStyle::Milkdrop => Effect::Glow(GLOWS[n % GLOWS.len()]),
    }
}

pub struct Visuals {
    width: usize,
    height: usize,
    now: Vec<Color>,
    last: Vec<Color>,
    palette: [Color; 5],
    /// What the palette turns into.
    wanted: [Color; 5],
    style: VisualStyle,
    /// Which of them it is.
    turn: usize,
    effect: Effect,
    /// The one before, while it goes away.
    old: Effect,
    /// Since the effect began, and since the start.
    age: f32,
    time: f32,
    /// Goes on faster with loud music.
    drift: f32,
    /// Counts the beats, and how much of the last one is left.
    beats: usize,
    kick: f32,
    since: f32,
    /// How far the colors had gone at the last beat.
    glided: f32,
    /// The bass as it was lately.
    usual: f32,
    levels: [f32; 3],
    wave: [f32; WAVE],
}

fn color(rgb: u32) -> Color {
    [16, 8, 0].map(|shift| ((rgb >> shift) & 255) as f32)
}

fn mix(from: Color, to: Color, part: f32) -> Color {
    [0, 1, 2].map(|i| from[i] + (to[i] - from[i]) * part)
}

/// Like `mix`, but strong colors stay strong in between.
fn blend(from: Color, to: Color, part: f32) -> Color {
    let color = mix(from, to, part);
    let gray = (color[0] + color[1] + color[2]) / 3.0;
    let more = 1.0 + 3.2 * part * (1.0 - part);
    color.map(|part| (gray + (part - gray) * more).clamp(0.0, 255.0))
}

/// From 0 to 1, slow at both ends.
fn smooth(part: f32) -> f32 {
    let part = part.clamp(0.0, 1.0);
    part * part * (3.0 - 2.0 * part)
}

fn turn((x, y): (f32, f32), angle: f32) -> (f32, f32) {
    let (sin, cos) = angle.sin_cos();
    (x * cos - y * sin, x * sin + y * cos)
}

/// Colors for a song, one of them from its cover.
fn palette(seed: usize, tint: [u8; 3]) -> [Color; 5] {
    let mut palette = PALETTES[seed % PALETTES.len()].map(color);
    let tint = tint.map(f32::from);
    let most = tint.iter().copied().fold(1.0, f32::max);
    let least = tint.iter().copied().fold(255.0, f32::min);
    // A cover without a color says nothing.
    if most > 40.0 && (most - least) / most > 0.35 {
        palette[0] = tint.map(|part| part * 235.0 / most);
    }
    palette
}

impl Visuals {
    /// `tall` is the height as a multiple of the width, and `seed` chooses the
    /// first effect.
    pub fn new(style: VisualStyle, tall: f32, seed: usize, tint: [u8; 3]) -> Self {
        let width = if tall < 0.8 { WIDE } else { UPRIGHT };
        let height = (width as f32 * tall.clamp(0.4, 3.0)) as usize;
        let palette = palette(seed, tint);
        let turn = seed / PALETTES.len();
        let first = effect(style, turn);
        let ground = match style {
            VisualStyle::Modern => palette[2],
            VisualStyle::Milkdrop => [0.0; 3],
        };
        let mut new = Self {
            width,
            height,
            now: vec![ground; width * height],
            last: vec![ground; width * height],
            palette,
            wanted: palette,
            style,
            turn,
            effect: first,
            old: first,
            age: TURNS,
            time: seed as f32 % 97.0,
            drift: seed as f32 % 53.0,
            beats: 0,
            kick: 0.0,
            since: 0.0,
            glided: 0.0,
            usual: 0.0,
            levels: [0.0; 3],
            wave: [0.0; WAVE],
        };
        // Nobody sees it begin.
        for n in 0..45 {
            let level = if n % 15 == 0 { 0.8 } else { 0.2 };
            let sound = Sound {
                levels: [level; 3],
                ..Default::default()
            };
            new.draw(1.0 / 30.0, &sound);
        }
        new.age = TURNS;
        new
    }

    /// The colors of another song, which come in softly.
    pub fn set_song(&mut self, seed: usize, tint: [u8; 3]) {
        self.wanted = palette(seed, tint);
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn pixels(&self) -> impl Iterator<Item = [u8; 3]> + '_ {
        self.now.iter().map(|color| color.map(|part| part as u8))
    }

    /// Goes on with the next effect: its shapes grow while those of the old one
    /// shrink, and one movement turns into the other.
    pub fn next(&mut self) {
        // Not in the middle of another change.
        if self.age < TURNS {
            return;
        }
        self.turn += 1;
        self.change();
    }

    fn change(&mut self) {
        self.old = self.effect;
        self.effect = effect(self.style, self.turn);
        self.age = 0.0;
    }

    /// Goes over into the other style as into the next effect.
    pub fn set_style(&mut self, style: VisualStyle) {
        if self.style != style && self.age >= TURNS {
            self.style = style;
            self.change();
        }
    }

    /// The colour a beat brings, `n` beats ago.
    fn shade(&self, n: usize) -> Color {
        self.palette[(self.beats + 5 - n % 5) % 5]
    }

    /// How far the colors went since the last beat, from 0 to 1.
    fn gliding(&self) -> f32 {
        smooth(self.since * 1.6) * 0.8
    }

    /// Light that falls softly onto a shape from a place that moves around.
    fn iris(&self, color: Color, x: f32, y: f32) -> Color {
        let (lx, ly) = (
            0.7 * (self.drift * 0.31).sin(),
            0.9 * (self.drift * 0.23).cos(),
        );
        let far = ((x - lx) * (x - lx) + (y - ly) * (y - ly)) / 1.4;
        let near = 1.0 / (1.0 + far * far * 4.0);
        mix(color, self.palette[4], near * 0.3)
    }

    fn listen(&mut self, seconds: f32, sound: &Sound) {
        for (level, new) in self.levels.iter_mut().zip(sound.levels) {
            // Up at once, and down softly.
            *level = new.max(*level - seconds * 3.0).clamp(0.0, 1.0);
        }
        for (value, new) in self.wave.iter_mut().zip(sound.wave) {
            *value += (new - *value) * 0.6;
        }
        let part = 1.0 - (-seconds * 3.0 / FADES).exp();
        for (now, wanted) in self.palette.iter_mut().zip(self.wanted) {
            *now = mix(*now, wanted, part);
        }
        self.since += seconds;
        let bass = sound.levels[0];
        let beat = bass > self.usual + 0.22 && self.since > 0.24;
        self.usual += (bass - self.usual) * (seconds * 5.0).min(1.0);
        self.kick = (self.kick - seconds * 3.5).max(0.0);
        // Without a beat it also goes on.
        if beat || self.since > 2.5 {
            self.glided = self.gliding();
            self.beats += 1;
            self.since = 0.0;
            self.kick = if beat { 1.0 } else { 0.3 };
        }
        if (beat && self.age > STAYS) || self.age > LONGEST {
            self.next();
        }
    }

    /// The next picture, after `seconds`.
    pub fn draw(&mut self, seconds: f32, sound: &Sound) {
        self.listen(seconds, sound);
        let loud = (self.levels[0] + self.levels[1]) / 2.0;
        self.time += seconds;
        self.age += seconds;
        self.drift += seconds * (0.35 + 1.3 * loud);
        std::mem::swap(&mut self.now, &mut self.last);
        let mut now = std::mem::take(&mut self.now);
        self.stir(&mut now, seconds * 30.0);
        // The old one is gone after two thirds, and the new one begins after
        // one third.
        let part = self.age / TURNS;
        let (gone, there) = (smooth(part * 1.5), smooth(part * 1.5 - 0.5));
        if gone < 1.0 {
            self.paint(&mut now, self.old, 1.0 - gone);
        }
        if there > 0.0 {
            self.paint(&mut now, self.effect, there);
        }
        self.now = now;
    }

    fn heard<'a>(&'a self, wave: &'a dyn Fn(f32) -> f32) -> Heard<'a> {
        Heard {
            levels: self.levels,
            kick: self.kick,
            drift: self.drift,
            tall: self.height as f32 / self.width as f32,
            wave,
        }
    }

    /// How much light is left of the last picture, how far its colors go on and
    /// how sharp it stays.
    fn trail(&self, steps: f32) -> ([f32; 3], f32) {
        let of = |effect: Effect| match effect {
            Effect::Glow(glow) => {
                let fade = glow.fade(steps);
                (glow.hues(steps).map(|part| part * fade), 1.0)
            }
            _ => ([1.0, 0.0, 0.0], 1.2),
        };
        let (old, new) = (of(self.old), of(self.effect));
        let part = smooth(self.age / TURNS);
        (mix(old.0, new.0, part), old.1 + (new.1 - old.1) * part)
    }

    /// From -1 to 1 across, and the same scale down from the middle.
    fn place(&self, column: f32, row: f32) -> (f32, f32) {
        let half = self.width as f32 / 2.0;
        (
            (column + 0.5) / half - 1.0,
            (row + 0.5 - self.height as f32 * 0.4) / half,
        )
    }

    /// Where the color of this place was in the last picture.
    fn before(&self, place: (f32, f32), steps: f32) -> (f32, f32) {
        let new = self.moved(self.effect, place, steps);
        let part = smooth(self.age / TURNS);
        if part >= 1.0 {
            return new;
        }
        let old = self.moved(self.old, place, steps);
        (
            old.0 + (new.0 - old.0) * part,
            old.1 + (new.1 - old.1) * part,
        )
    }

    fn moved(&self, effect: Effect, (x, y): (f32, f32), steps: f32) -> (f32, f32) {
        let (kick, drift) = (self.kick, self.drift);
        match effect {
            Effect::Echo => {
                let zoom = 1.0 - (0.022 + 0.035 * kick) * steps;
                let way = 0.012 * (drift * 0.4).sin() * steps;
                turn((x * zoom, y * zoom), way)
            }
            Effect::Ribbons => {
                let away = (0.012 + 0.02 * kick) * steps;
                let sway = 0.012 * (y * 2.2 + drift * 1.2).sin() * (1.0 - x * x) * steps;
                (x + sway, y - away * (y * 6.0).clamp(-1.0, 1.0))
            }
            Effect::Flower => {
                let far = x.hypot(y);
                let zoom = 1.0 - (0.018 + 0.022 * kick) * steps;
                let way = 0.035 * (drift * 0.3).sin() * (1.0 - far * 0.5) * steps;
                turn((x * zoom, y * zoom), way)
            }
            Effect::Paint => {
                let strong = (0.008 + 0.014 * kick) * steps;
                let (sx, sy) = (x * 2.3, y * 2.3);
                (
                    x + strong * ((sy + drift).sin() + (sy * 1.7 - drift * 0.6 + sx).cos()),
                    y + strong * ((sx - drift * 0.8).cos() + (sx * 1.6 + drift * 0.5).sin()),
                )
            }
            Effect::Tunnel => {
                let zoom = 1.0 + (0.026 + 0.03 * kick) * steps;
                let way = 0.018 * (drift * 0.35).sin() * steps;
                // The end of the tunnel moves around.
                let (mx, my) = self.end();
                let (x, y) = turn(((x - mx) * zoom, (y - my) * zoom), way);
                (x + mx, y + my)
            }
            Effect::Bars => {
                let away = (0.012 + 0.024 * kick) * steps;
                (x, y - away * (y * 5.0).clamp(-1.0, 1.0))
            }
            // The wave does not move anything.
            Effect::Glow(glow) => glow.moved((x, y), steps, &self.heard(&|_| 0.0)),
        }
    }

    fn end(&self) -> (f32, f32) {
        let way = self.drift * 0.4;
        (0.25 * way.sin(), 0.3 * (way * 0.8).cos())
    }

    /// Moves the last picture.
    fn stir(&self, now: &mut [Color], steps: f32) {
        let half = self.width as f32 / 2.0;
        let across = self.width.div_ceil(CELL) + 1;
        let down = self.height.div_ceil(CELL) + 1;
        let mut points = Vec::with_capacity(across * down);
        for row in 0..down {
            for column in 0..across {
                let place = self.place((column * CELL) as f32, (row * CELL) as f32);
                let (x, y) = self.before(place, steps);
                points.push((
                    (x + 1.0) * half - 0.5,
                    y * half + self.height as f32 * 0.4 - 0.5,
                ));
            }
        }
        let (right, bottom) = ((self.width - 1) as f32, (self.height - 1) as f32);
        let ([own, second, third], steep) = self.trail(steps);
        let plain = own == 1.0;
        // Old light goes out in the end instead of leaving a haze.
        let dim = 0.5 * steps;
        for (row, line) in now.chunks_exact_mut(self.width).enumerate() {
            let (cell, below) = (row / CELL, (row % CELL) as f32 / CELL as f32);
            let at = |column: usize| {
                let (one, two) = (
                    points[cell * across + column],
                    points[(cell + 1) * across + column],
                );
                (
                    one.0 + (two.0 - one.0) * below,
                    one.1 + (two.1 - one.1) * below,
                )
            };
            for (n, part) in line.chunks_mut(CELL).enumerate() {
                let (mut x, mut y) = at(n);
                let next = at(n + 1);
                let (dx, dy) = ((next.0 - x) / CELL as f32, (next.1 - y) / CELL as f32);
                for pixel in part {
                    let [r, g, b] = self.sample(x.clamp(0.0, right), y.clamp(0.0, bottom), steep);
                    *pixel = match plain {
                        true => [r, g, b],
                        false => [
                            r * own + g * second + b * third,
                            g * own + b * second + r * third,
                            b * own + r * second + g * third,
                        ]
                        .map(|part| (part - dim).clamp(0.0, 255.0)),
                    };
                    x += dx;
                    y += dy;
                }
            }
        }
    }

    fn sample(&self, x: f32, y: f32, steep: f32) -> Color {
        let (column, row) = (x as usize, y as usize);
        // Steeper than usual, or edges would get softer with every picture.
        let sharp = |part: f32| ((part - 0.5) * steep + 0.5).clamp(0.0, 1.0);
        let (px, py) = (sharp(x.fract()), sharp(y.fract()));
        let here = row * self.width + column;
        let right = usize::from(column + 1 < self.width);
        let below = if row + 1 < self.height { self.width } else { 0 };
        let last = &self.last;
        mix(
            mix(last[here], last[here + right], px),
            mix(last[here + below], last[here + below + right], px),
            py,
        )
    }

    /// The wave there, from 0 to 1 along it.
    fn wave(&self, at: f32) -> f32 {
        let at = at.clamp(0.0, 1.0) * (WAVE - 1) as f32;
        let one = at as usize;
        let two = (one + 1).min(WAVE - 1);
        self.wave[one] + (self.wave[two] - self.wave[one]) * at.fract()
    }

    /// Light at places along the palette, which is a circle here.
    fn shine(&self, now: &mut [Color], glow: Glow, grown: f32) {
        let wave = |at: f32| self.wave(at);
        let half = self.width as f32 / 2.0;
        let middle = self.height as f32 * 0.4;
        // Dark colors do not shine.
        let bright = self.palette.map(|color| {
            let most = color.iter().copied().fold(1.0, f32::max);
            let least = color.iter().copied().fold(most, f32::min) * 0.85;
            color.map(|part| (part - least) * 255.0 / (most - least).max(1.0))
        });
        glow.draw(&self.heard(&wave), &mut |(x, y), wide, light, at| {
            let at = at.rem_euclid(1.0) * 5.0;
            let color = blend(
                bright[at as usize % 5],
                bright[(at as usize + 1) % 5],
                at.fract(),
            );
            let (x, y) = ((x + 1.0) * half - 0.5, y * half + middle - 0.5);
            let wide = (wide * half).max(1.0);
            let reach = |from: f32, most: usize| {
                let first = (from - wide).ceil().max(0.0) as usize;
                let last = (from + wide).floor().min(most as f32 - 1.0);
                first..(last + 1.0).max(0.0) as usize
            };
            let light = light * grown;
            for row in reach(y, self.height) {
                for column in reach(x, self.width) {
                    let far = (column as f32 - x).powi(2) + (row as f32 - y).powi(2);
                    let near = (1.0 - far / (wide * wide)).max(0.0);
                    // White in the middle of the line.
                    let part = near * light;
                    let color = mix(color, [255.0; 3], near * near * near * 0.5);
                    let pixel = &mut now[row * self.width + column];
                    *pixel = [0, 1, 2].map(|i| pixel[i].max(color[i] * part));
                }
            }
        });
    }

    /// Draws what is new. The shapes have their full size if `grown` is 1.
    fn paint(&self, now: &mut [Color], effect: Effect, grown: f32) {
        let [bass, middle, treble] = self.levels;
        let (kick, drift) = (self.kick, self.drift);
        // From one beat to the next the colors glide on, so what is sent away
        // becomes a soft gradient with a sharp edge, like an iris.
        let new = smooth(self.since / TURNED);
        let glide = |n: usize| {
            let old = blend(self.shade(n + 1), self.shade(n + 4), self.glided);
            let now = blend(self.shade(n), self.shade(n + 3), self.gliding());
            mix(old, now, new)
        };
        let (one, two, three) = (glide(0), glide(1), glide(3));
        // How much of a pixel is inside, if its middle is `far` outside.
        let half = self.width as f32 / 2.0;
        let inside = |far: f32| (0.5 - far * half).clamp(0.0, 1.0);
        let mut all = |draw: &dyn Fn(f32, f32) -> Option<(Color, f32)>| {
            for (row, line) in now.chunks_exact_mut(self.width).enumerate() {
                for (column, pixel) in line.iter_mut().enumerate() {
                    let (x, y) = self.place(column as f32, row as f32);
                    if let Some((color, part)) = draw(x, y).filter(|(_, part)| *part > 0.0) {
                        let color = self.iris(color, x, y);
                        *pixel = mix(*pixel, color, part);
                    }
                }
            }
        };
        match effect {
            Effect::Glow(glow) => self.shine(now, glow, grown),
            Effect::Echo => {
                let leaves = 3.0 + (self.beats / 8 % 5) as f32;
                let size = (0.2 + 0.16 * bass + 0.1 * kick) * grown;
                all(&|x, y| {
                    let far = x.hypot(y);
                    if far > 0.8 {
                        return None;
                    }
                    let angle = y.atan2(x);
                    let edge = 1.0 + 0.28 * (angle * leaves + drift * 0.9).cos();
                    let out = inside(far - size * edge);
                    let core = inside(far - size * edge * 0.45);
                    Some((mix(one, two, core), out))
                });
            }
            Effect::Ribbons => {
                let ribbons = [
                    (one, 0.0, bass),
                    (two, 0.16, middle),
                    (three, -0.16, treble),
                ];
                let heights: Vec<[f32; 3]> = (0..self.width)
                    .map(|column| {
                        let x = column as f32 / self.width as f32;
                        [0, 1, 2].map(|n| {
                            let slow = (x * 4.0 + drift * (1.0 + n as f32 * 0.3)).sin();
                            ribbons[n].1 + slow * 0.12 + self.wave(x) * (0.55 - 0.12 * n as f32)
                        })
                    })
                    .collect();
                all(&|x, y| {
                    let column = ((x + 1.0) / 2.0 * self.width as f32) as usize;
                    let place = heights[column.min(self.width - 1)];
                    (0..3).find_map(|n| {
                        let wide = (0.035 + 0.07 * ribbons[n].2 + 0.03 * kick) * grown;
                        let part = inside((y - place[n]).abs() - wide);
                        (part > 0.0).then_some((ribbons[n].0, part))
                    })
                });
            }
            Effect::Flower => {
                let sectors = 5.0 + (self.beats / 12 % 4) as f32;
                let size = 0.3 + 0.22 * bass;
                all(&|x, y| {
                    let far = x.hypot(y);
                    if far > 1.1 {
                        return None;
                    }
                    let slice = TAU / sectors;
                    let angle = (y.atan2(x) + drift * 0.25).rem_euclid(slice);
                    // From 0 at the tip of a petal to 1 between two.
                    let fold = (angle - slice / 2.0).abs() / (slice / 2.0);
                    let edge = size * (1.25 - 0.7 * fold * fold) + 0.35 * self.wave(fold * 0.9);
                    let edge = edge * grown;
                    let petal = inside((far - edge).abs() - (0.03 + 0.05 * middle) * grown);
                    let heart = inside(far - (0.09 + 0.07 * kick) * grown);
                    match heart > 0.0 {
                        true => Some((three, heart)),
                        false => Some((one, petal)),
                    }
                });
            }
            Effect::Paint => {
                let drop = |n: usize| {
                    let n = n as f32;
                    let way = drift * (0.5 + 0.13 * n) + n * 1.9;
                    let size = 0.1 + 0.1 * self.levels[n as usize % 3] + 0.05 * kick;
                    (
                        0.75 * way.sin(),
                        1.25 * (way * 0.77 + n).cos(),
                        size * grown,
                    )
                };
                let drops: Vec<_> = (0..5)
                    .map(|n| {
                        (
                            drop(n),
                            blend(
                                self.palette[n],
                                self.palette[(n + 1) % 5],
                                self.gliding() * 0.7,
                            ),
                        )
                    })
                    .collect();
                all(&|x, y| {
                    drops.iter().find_map(|((px, py, size), color)| {
                        let part = inside((x - px).hypot(y - py) - size);
                        (part > 0.0).then_some((*color, part))
                    })
                });
            }
            Effect::Tunnel => {
                let tall = self.height as f32 / self.width as f32;
                let wide = (0.05 + 0.1 * bass) * grown;
                all(&|x, y| {
                    let y = y - 0.2 * tall;
                    // The wave runs along the sides.
                    let side = 0.12 * grown * self.wave((y / tall + 1.0) / 2.0).abs();
                    let top = 0.12 * grown * self.wave((x + 1.0) / 2.0).abs();
                    let far = (1.0 - side - x.abs()).min(tall - top - y.abs());
                    Some((one, inside(far - wide)))
                });
            }
            Effect::Bars => {
                let wide = 2.0 / BARS as f32;
                let bars: Vec<(Color, f32)> = (0..BARS)
                    .map(|n| {
                        // The bass is in the middle.
                        let off = n.abs_diff(BARS / 2);
                        let level = self.levels[off.min(2)];
                        let own = self.wave(n as f32 / (BARS - 1) as f32).abs();
                        let slow = 0.08 * (drift * 1.7 + n as f32 * 1.3).sin();
                        // Neighbours never have the same color.
                        let shade = glide((n * 2 + off) % 5);
                        (
                            shade,
                            (0.16 + 0.34 * level + 0.4 * own + slow).max(0.0) * grown,
                        )
                    })
                    .collect();
                all(&|x, y| {
                    let n = (((x + 1.0) / wide) as usize).min(BARS - 1);
                    let (color, long) = bars[n];
                    let across = x + 1.0 - (n as f32 + 0.5) * wide;
                    let past = (y.abs() - long).max(0.0);
                    Some((color, inside(across.hypot(past) - wide / 2.0 * grown)))
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(n: usize) -> Sound {
        let time = n as f32 / 30.0;
        let bass = (-(time % 0.5) * 9.0).exp();
        let mut sound = Sound {
            levels: [bass, 0.5, 0.3],
            ..Default::default()
        };
        for (n, value) in sound.wave.iter_mut().enumerate() {
            *value = (n as f32 * 0.2 + time * 20.0).sin() * bass;
        }
        sound
    }

    fn count(visuals: &Visuals) -> usize {
        let coarse = |pixel: [u8; 3]| pixel.map(|part| part / 32);
        let colors: std::collections::HashSet<_> = visuals.pixels().map(coarse).collect();
        colors.len()
    }

    fn all() -> impl Iterator<Item = (VisualStyle, usize)> {
        let flat = (0..FLAT.len()).map(|n| (VisualStyle::Modern, n));
        flat.chain((0..GLOWS.len()).map(|n| (VisualStyle::Milkdrop, n)))
    }

    #[test]
    fn every_effect_fills_the_picture_and_moves() {
        for (style, effect) in all() {
            let name = super::effect(style, effect);
            let mut visuals = Visuals::new(style, 2.2, effect * PALETTES.len(), [0; 3]);
            assert_eq!(visuals.pixels().count(), visuals.width() * visuals.height());
            for n in 0..60 {
                visuals.draw(1.0 / 30.0, &song(n));
            }
            let before: Vec<_> = visuals.pixels().collect();
            for n in 60..75 {
                visuals.draw(1.0 / 30.0, &song(n));
            }
            let moved = before.iter().zip(visuals.pixels());
            let moved = moved.filter(|(one, two)| *one != two).count();
            assert!(moved > before.len() / 20, "{name:?}: {moved}");
            assert!(count(&visuals) >= 3, "{name:?}");
        }
    }

    /// Writes pictures of all effects to look at.
    #[test]
    #[ignore = "makes pictures"]
    fn pictures() {
        let to = std::path::PathBuf::from(std::env::var_os("PICTURES").unwrap());
        let tall = std::env::var("TALL").map_or(2.0, |tall| tall.parse().unwrap());
        let tint = std::env::var("COLORS").map_or(0, |n| n.parse().unwrap());
        for (style, effect) in all().filter(|(style, _)| *style == VisualStyle::Milkdrop) {
            let mut visuals = Visuals::new(style, tall, effect * PALETTES.len() + tint, [0; 3]);
            let mut longest = 0;
            for n in 0..150 {
                let since = std::time::Instant::now();
                visuals.draw(1.0 / 30.0, &song(n));
                longest = longest.max(since.elapsed().as_micros());
            }
            let mut file =
                format!("P6 {} {} 255\n", visuals.width(), visuals.height()).into_bytes();
            file.extend(visuals.pixels().flatten());
            std::fs::write(to.join(format!("{style:?}-{effect}.ppm")), file).unwrap();
            println!("{style:?} {effect}: {longest} µs");
        }
    }

    #[test]
    fn goes_on_with_the_beat() {
        let mut visuals = Visuals::new(VisualStyle::Modern, 1.0, 0, [0; 3]);
        let first = visuals.effect;
        let mut changed = None;
        for n in 0..30 * 30 {
            visuals.draw(1.0 / 30.0, &song(n));
            if visuals.effect != first && changed.is_none() {
                changed = Some(n as f32 / 30.0);
            }
        }
        let changed = changed.unwrap();
        assert!(
            (STAYS - TURNS - 0.1..STAYS + 1.0).contains(&changed),
            "{changed}"
        );
    }

    #[test]
    fn never_flashes() {
        // Not more than a part of the picture changes from one to the next.
        let both = all().flat_map(|which| [(which, 2.0), (which, 0.56)]);
        // Each on its own, as there is a lot to calculate.
        std::thread::scope(|scope| {
            for (which, tall) in both {
                scope.spawn(move || flash_free(which, tall));
            }
        });
    }

    fn flash_free((style, effect): (VisualStyle, usize), tall: f32) {
        let mut visuals = Visuals::new(style, tall, effect * PALETTES.len() + 1, [0; 3]);
        let light = |visuals: &Visuals| {
            let sum: u64 = visuals
                .pixels()
                .map(|[r, g, b]| 2 * u64::from(r) + 7 * u64::from(g) + u64::from(b))
                .sum();
            sum as f32 / (visuals.width() * visuals.height()) as f32 / 2550.0
        };
        let mut before = light(&visuals);
        for n in 0..300 {
            // Neither while one effect turns into the next.
            if n == 120 {
                visuals.next();
                visuals.set_song(3, [30, 200, 90]);
            }
            // Nor while one style does.
            if n == 200 {
                visuals.set_style(match style {
                    VisualStyle::Modern => VisualStyle::Milkdrop,
                    VisualStyle::Milkdrop => VisualStyle::Modern,
                });
                assert_ne!(visuals.style, style);
            }
            visuals.draw(1.0 / 30.0, &song(n));
            let now = light(&visuals);
            assert!(
                (now - before).abs() < 0.12,
                "{style:?} {effect}, {tall}: {before} to {now}"
            );
            before = now;
        }
    }
}
