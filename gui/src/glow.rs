//! Effects of the visualizer in the manner of MilkDrop: lines of light on a
//! dark ground, drawn by the wave of the sound. Each picture takes the last one
//! along, turned, stirred and a little darker, so all light leaves a trail.

use std::f32::consts::TAU;

const STRONG: f32 = 1.035;

/// What draws the light.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Line {
    /// Closed rings.
    Ring,
    /// The wave against itself, as on an oscilloscope.
    Scope,
    /// From one side to the other.
    Horizon,
    /// Arms from the middle to the outside.
    Spiral,
    /// Points on their orbits.
    Comets,
    /// Points everywhere, which show how the picture moves.
    Stars,
}

/// How one of them looks and moves. All movements are for a 30th of a second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glow {
    line: Line,
    /// So many times around the middle.
    copies: usize,
    /// How far all comes closer, and how much of that is only outside.
    zoom: f32,
    outside: f32,
    turn: f32,
    /// How much more the middle turns.
    whirl: f32,
    stir: f32,
    /// Everything rises.
    rise: f32,
    /// How much light is left.
    keep: f32,
    /// How far the trails go on to other colors, as an angle.
    hue: f32,
}

const CALM: Glow = Glow {
    line: Line::Ring,
    copies: 1,
    zoom: 0.02,
    outside: 0.0,
    turn: 0.0,
    whirl: 0.0,
    stir: 0.0,
    rise: 0.0,
    keep: 0.965,
    hue: 0.02,
};

pub const GLOWS: [Glow; 8] = [
    Glow {
        turn: 0.012,
        whirl: 0.03,
        stir: 0.004,
        ..CALM
    },
    Glow {
        line: Line::Scope,
        copies: 6,
        zoom: 0.026,
        turn: -0.01,
        hue: 0.035,
        ..CALM
    },
    Glow {
        line: Line::Horizon,
        zoom: 0.004,
        stir: 0.007,
        rise: 0.014,
        keep: 0.972,
        ..CALM
    },
    Glow {
        line: Line::Spiral,
        copies: 3,
        zoom: 0.012,
        outside: 0.02,
        turn: 0.02,
        ..CALM
    },
    Glow {
        line: Line::Stars,
        zoom: -0.012,
        whirl: 0.06,
        stir: 0.006,
        keep: 0.955,
        ..CALM
    },
    Glow {
        line: Line::Ring,
        copies: 5,
        zoom: 0.03,
        turn: 0.018,
        hue: 0.05,
        ..CALM
    },
    Glow {
        line: Line::Comets,
        copies: 4,
        zoom: 0.01,
        whirl: 0.045,
        stir: 0.004,
        keep: 0.975,
        ..CALM
    },
    Glow {
        line: Line::Horizon,
        copies: 4,
        zoom: 0.022,
        outside: 0.012,
        stir: 0.003,
        hue: 0.03,
        ..CALM
    },
];

/// What the effects follow.
pub struct Heard<'a> {
    pub levels: [f32; 3],
    /// What is left of the last beat, from 1 to 0.
    pub kick: f32,
    /// Goes on faster with loud music.
    pub drift: f32,
    /// The height as a multiple of the width.
    pub tall: f32,
    /// From 0 to 1 along it.
    pub wave: &'a dyn Fn(f32) -> f32,
}

/// How a line looks at one place.
#[derive(Clone, Copy)]
struct Point {
    place: (f32, f32),
    wide: f32,
    light: f32,
    color: f32,
}

/// Calls `dot` along a line, from 0 to 1, without gaps where it is steep.
fn trace(points: usize, line: impl Fn(f32) -> Point, mut dot: impl FnMut(Point)) {
    const MOST: f32 = 12.0;
    let mut last: Option<Point> = None;
    for n in 0..=points {
        let next = line(n as f32 / points as f32);
        if let Some(last) = last {
            let (x, y) = (next.place.0 - last.place.0, next.place.1 - last.place.1);
            let parts = (x.hypot(y) / (next.wide * 0.6)).ceil().clamp(1.0, MOST);
            for part in 0..parts as usize {
                let part = part as f32 / parts;
                let place = (last.place.0 + x * part, last.place.1 + y * part);
                dot(Point { place, ..last });
            }
        }
        last = Some(next);
    }
}

fn turn((x, y): (f32, f32), angle: f32) -> (f32, f32) {
    let (sin, cos) = angle.sin_cos();
    (x * cos - y * sin, x * sin + y * cos)
}

impl Glow {
    /// Where the light of this place was before.
    pub fn moved(&self, (x, y): (f32, f32), steps: f32, heard: &Heard) -> (f32, f32) {
        let (kick, drift) = (heard.kick, heard.drift);
        let far = x.hypot(y);
        let zoom = self.zoom * (1.0 + 1.2 * kick) + self.outside * far;
        // Now to one side, now to the other.
        let sway = (drift * 0.23).sin();
        let way = self.turn * (0.4 + sway) + self.whirl * sway / (1.0 + 4.0 * far * far);
        let (tx, ty) = turn((x, y), way * steps);
        let stir = self.stir * (1.0 + kick) * steps;
        (
            tx * (1.0 - zoom * steps)
                + stir * ((ty * 3.1 + drift).sin() + (tx * 2.3 - drift * 0.7).cos()),
            ty * (1.0 - zoom * steps)
                + stir * ((tx * 2.7 - drift * 0.9).cos() + (ty * 1.9 + drift * 0.6).sin())
                + self.rise * steps,
        )
    }

    /// What is left of the light after so many steps.
    pub fn fade(&self, steps: f32) -> f32 {
        self.keep.powf(steps)
    }

    /// The colors of the trails, turned around gray.
    pub fn hues(&self, steps: f32) -> [f32; 3] {
        let (sin, cos) = (self.hue * steps).sin_cos();
        let third = (1.0 - cos) / 3.0;
        let side = sin / 3f32.sqrt();
        // Mixed colors get grayer, and this keeps them strong.
        let strong = STRONG.powf(steps);
        [cos + third, third - side, third + side]
            .map(|part| (part - 1.0 / 3.0) * strong + 1.0 / 3.0)
    }

    /// Calls `dot` for every point of light: its place, how wide it is, how
    /// bright from 0 to 1, and which color, where 1 is the first again.
    pub fn draw(&self, heard: &Heard, dot: &mut dyn FnMut((f32, f32), f32, f32, f32)) {
        let [bass, middle, treble] = heard.levels;
        let (kick, drift) = (heard.kick, heard.drift);
        let wave = |at: f32| (heard.wave)(at) + 0.05 * (at * 19.0 + drift * 2.0).sin();
        // Has no gap where the end meets the beginning.
        let closed = |at: f32| wave((2.0 * at.fract() - 1.0).abs());
        let slice = TAU / self.copies as f32;
        let thin = 0.011 + 0.009 * kick;
        let mut around = |point: Point| {
            for n in 0..self.copies {
                let place = turn(point.place, slice * n as f32);
                dot(place, point.wide, point.light, point.color);
            }
        };
        let point = |place: (f32, f32), color: f32| Point {
            place,
            wide: thin,
            light: 1.0,
            color,
        };
        match self.line {
            Line::Ring => {
                let many = self.copies > 1;
                let size = if many { 0.2 } else { 0.36 } + 0.16 * bass + 0.06 * kick;
                let away = if many { 0.34 + 0.1 * middle } else { 0.0 };
                for ring in 0..2 {
                    let size = size * (1.0 - 0.45 * ring as f32);
                    let line = |at: f32| {
                        let far = size + 0.34 * size.sqrt() * closed(at * (1 + ring) as f32);
                        let (sin, cos) = (at * TAU + drift * 0.4).sin_cos();
                        let place = (away + far * cos, far * sin);
                        let color = at + 0.5 * ring as f32 + drift * 0.11;
                        point(turn(place, drift * 0.3), color)
                    };
                    trace(360, line, &mut around);
                }
            }
            Line::Scope => {
                let size = 0.3 + 0.25 * bass;
                let line = |at: f32| {
                    let way = at * TAU;
                    let x = 0.12 + size * (0.5 * (way * 2.0 + drift).sin() + closed(at));
                    let y = size * (0.5 * (way * 3.0).cos() + closed(at + 0.27));
                    point(turn((x, y), drift * 0.21), at + drift * 0.13)
                };
                trace(300, line, &mut around);
            }
            Line::Horizon => {
                let many = self.copies > 1;
                for line in 0..if many { 1 } else { 3 } {
                    let n = line as f32;
                    let low = match many {
                        true => 0.42 + 0.2 * middle,
                        false => 0.3 * heard.tall - 0.24 * n,
                    };
                    let line = |at: f32| {
                        let x = at * 2.4 - 1.2;
                        let slow = (x * 2.6 + drift * (1.0 + 0.4 * n) + n * 2.0).sin();
                        let y = 0.14 * slow + (0.6 - 0.08 * n) * closed(at + 0.3 * n);
                        point((x, y + low), at * 0.6 + n * 0.33 + drift * 0.09)
                    };
                    trace(360, line, &mut around);
                }
            }
            Line::Spiral => {
                let long = heard.tall.max(1.0) * 0.9;
                let line = |at: f32| {
                    let bend = at * 4.2 + drift * 0.5 + 0.5 * wave(at) * (1.0 + bass);
                    Point {
                        wide: thin * (1.0 + at),
                        light: 1.0 - 0.5 * at,
                        ..point(turn((0.04 + at * long, 0.0), bend), at + drift * 0.12)
                    }
                };
                trace(300, line, &mut around);
            }
            Line::Comets => {
                for n in 0..5 {
                    let n = n as f32;
                    let way = drift * (0.7 + 0.17 * n) + n * 1.3;
                    let far = 0.2 + 0.14 * n + 0.2 * wave(0.1 + n * 0.19);
                    around(Point {
                        wide: 0.03 + 0.05 * heard.levels[n as usize % 3] + 0.02 * kick,
                        ..point((far * way.cos(), far * way.sin()), n * 0.2 + drift * 0.07)
                    });
                }
                let line = |at: f32| {
                    let far = 0.1 + 0.1 * bass + 0.2 * closed(at);
                    point(turn((far, 0.0), at * slice), at + drift * 0.1)
                };
                trace(180, line, &mut around);
            }
            Line::Stars => {
                let down = (heard.tall * 5.0).ceil() as i32;
                for row in -down..=down {
                    for column in -5..=5 {
                        let (x, y) = (column as f32 * 0.21, row as f32 * 0.21);
                        let far = x.hypot(y);
                        let pulse = 0.5 + 0.5 * (far * 5.0 - drift * 2.4).sin();
                        let shift = 0.05 * (drift + row as f32).sin();
                        around(Point {
                            place: (x + shift, y),
                            wide: 0.016 + 0.02 * pulse * bass,
                            light: (0.25 + 0.75 * pulse) * (0.6 + 0.4 * treble.max(kick)),
                            color: far * 0.5 + drift * 0.1,
                        });
                    }
                }
                let line = |at: f32| {
                    let far = 0.22 + 0.2 * bass + 0.35 * closed(at);
                    point(turn((far, 0.0), at * TAU), at + drift * 0.1)
                };
                trace(360, line, &mut around);
            }
        }
    }
}
