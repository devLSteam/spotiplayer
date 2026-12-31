//! Makes the small pictures of the visualizer as large as the screen of a
//! computer. The window draws without the graphics card there, and is only fast
//! enough for that if all layers are in one picture that needs no scaling.

use slint::{Rgb8Pixel, SharedPixelBuffer};

/// The grain repeats after so many pixels.
const SIDE: usize = 192;
/// Where the picture gets darker for what is in front of it: the part of the
/// width and how much of 255 is gone.
const SHADES: [(f32, f32); 3] = [(0.25, 0.0), (0.6, 184.0), (1.0, 200.0)];

/// Where a pixel is between two of the small picture, from 0 to 256.
type Between = (usize, i32);

pub struct Screen {
    /// How much brighter or darker each pixel gets, of 255.
    grain: Vec<i32>,
}

impl Default for Screen {
    fn default() -> Self {
        let mut seed = 0x2545_f491_u32;
        let grain = std::iter::repeat_with(|| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % 40) as i32 - 20
        });
        Self {
            grain: grain.take(SIDE * SIDE).collect(),
        }
    }
}

fn shade(at: f32) -> i32 {
    let mut before = (0.0, 0.0);
    for next in SHADES {
        if at < next.0 {
            let part = (at - before.0) / (next.0 - before.0);
            return 256 - (before.1 + (next.1 - before.1) * part) as i32;
        }
        before = next;
    }
    256 - before.1 as i32
}

/// Fills the length `to` with the middle of `from`.
fn between(from: usize, to: usize, scale: f32) -> Vec<Between> {
    let cut = (from as f32 - to as f32 / scale) / 2.0;
    let last = from.saturating_sub(2);
    let place = |n| {
        let at = (cut + (n as f32 + 0.5) / scale - 0.5).clamp(0.0, (from - 1) as f32);
        let one = (at as usize).min(last);
        (one, ((at - one as f32) * 256.0) as i32)
    };
    (0..to).map(place).collect()
}

/// One color of a pixel between two others.
#[inline(always)]
fn finish(a: i32, b: i32, part: i32, grain: i32, shade: i32, finer: i32) -> u8 {
    let color = (a + (((b - a) * part) >> 8)) >> 8;
    let room = if grain > 0 { 255 - color } else { color };
    (((color + ((room * grain) >> (8 + finer))) * shade) >> 8) as u8
}

impl Screen {
    /// `small` has rows of `width` pixels. `shaded` is for what is in front of
    /// the visualizer; else there is just enough grain to hide the steps
    /// between colors.
    pub fn enlarge(
        &self,
        small: &[[u8; 3]],
        width: usize,
        (across, down): (u32, u32),
        shaded: bool,
    ) -> SharedPixelBuffer<Rgb8Pixel> {
        let mut large = SharedPixelBuffer::new(across, down);
        let (across, down) = (across as usize, down as usize);
        let height = small.len() / width.max(1);
        if across == 0 || down == 0 || width < 2 || height < 2 {
            return large;
        }
        let scale = (across as f32 / width as f32).max(down as f32 / height as f32);
        let columns = between(width, across, scale);
        let rows = between(height, down, scale);
        let shades: Vec<i32> = (0..across)
            .map(|n| match shaded {
                true => shade(n as f32 / across as f32),
                false => 256,
            })
            .collect();
        let finer = if shaded { 0 } else { 3 };
        // Written out, as the app is built to be small and not to be fast.
        let row = |n: usize, line: &mut [Rgb8Pixel], mixed: &mut Vec<[i32; 3]>| {
            let (one, part) = rows[n];
            let above = &small[one * width..][..width];
            let below = &small[(one + 1) * width..][..width];
            mixed.clear();
            for (a, b) in above.iter().zip(below) {
                let (red, green, blue) = (i32::from(a[0]), i32::from(a[1]), i32::from(a[2]));
                mixed.push([
                    (red << 8) + (i32::from(b[0]) - red) * part,
                    (green << 8) + (i32::from(b[1]) - green) * part,
                    (blue << 8) + (i32::from(b[2]) - blue) * part,
                ]);
            }
            let grain = &self.grain[n % SIDE * SIDE..][..SIDE];
            let mut at = 0;
            for (pixel, (&(one, part), &shade)) in line.iter_mut().zip(columns.iter().zip(&shades))
            {
                let grain = grain[at];
                at += 1;
                if at == SIDE {
                    at = 0;
                }
                let (a, b) = (&mixed[one], &mixed[one + 1]);
                pixel.r = finish(a[0], b[0], part, grain, shade, finer);
                pixel.g = finish(a[1], b[1], part, grain, shade, finer);
                pixel.b = finish(a[2], b[2], part, grain, shade, finer);
            }
        };
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4));
        let part = down.div_ceil(threads);
        std::thread::scope(|scope| {
            for (n, lines) in large.make_mut_slice().chunks_mut(part * across).enumerate() {
                let row = &row;
                scope.spawn(move || {
                    let mut mixed = Vec::with_capacity(width);
                    for (m, line) in lines.chunks_mut(across).enumerate() {
                        row(n * part + m, line, &mut mixed);
                    }
                });
            }
        });
        large
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_the_screen_and_is_darker_at_the_right() {
        let screen = Screen::default();
        for size in [(1920, 1080), (1001, 563), (64, 900), (3, 2)] {
            let large = screen.enlarge(&[[200, 100, 50]; 48 * 27], 48, size, true);
            assert_eq!((large.width(), large.height()), size);
            let pixels = large.as_slice();
            let first = pixels[0];
            assert!((180..=210).contains(&first.r), "{first:?}");
            let last = pixels[pixels.len() - 1];
            assert!(last.r < 100, "{last:?}");
        }
        // As while the window is minimized.
        assert_eq!(screen.enlarge(&[[0; 3]; 4], 2, (0, 0), true).width(), 0);
    }

    #[test]
    fn keeps_the_places() {
        let mut small = [[0; 3]; 40 * 20];
        for (n, pixel) in small.iter_mut().enumerate() {
            if n / 40 >= 10 {
                *pixel = [255; 3];
            }
        }
        let large = Screen::default().enlarge(&small, 40, (400, 200), true);
        let at = |row: usize| large.as_slice()[row * 400].r;
        assert!(at(85) < 25 && at(115) > 230, "{} {}", at(85), at(115));
    }
}
