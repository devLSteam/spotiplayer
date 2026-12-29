use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use image::RgbImage;
use slint::{Color, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};
use spotiplayer_core::{fetch_image, Error, Result};

/// A decoded cover. Unlike `slint::Image` it can cross threads.
#[derive(Clone)]
pub struct Artwork {
    pub pixels: SharedPixelBuffer<Rgb8Pixel>,
    /// Background colour matching the cover, dark enough for white text.
    pub tint: Color,
}

pub fn cached(dir: &Path, url: &str, size: u32) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    dir.join(format!("{:016x}-{size}.jpg", hasher.finish()))
}

/// Like [`load`], but keeps a small copy in `dir` for the next time.
pub fn load_cached(dir: &Path, url: &str, size: u32) -> Result<Artwork> {
    let path = cached(dir, url, size);
    if let Ok(image) = image::open(&path) {
        return Ok(from_image(&image.into_rgb8()));
    }
    let art = load(url, size)?;
    let (width, height) = (art.pixels.width(), art.pixels.height());
    let saved = std::fs::create_dir_all(dir)
        .map_err(image::ImageError::IoError)
        .and_then(|()| {
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90).encode(
                art.pixels.as_bytes(),
                width,
                height,
                image::ExtendedColorType::Rgb8,
            )?;
            Ok(std::fs::write(&path, jpeg)?)
        });
    if let Err(e) = saved {
        log::warn!("cannot keep a cover: {e}");
    }
    Ok(art)
}

/// Removes the oldest copies outside of `wanted`, so that these take up no
/// more than `spare_size` bytes.
pub fn tidy(dir: &Path, wanted: &[(String, u32)], spare_size: u64) {
    let wanted: HashSet<PathBuf> = wanted
        .iter()
        .map(|(url, size)| cached(dir, url, *size))
        .collect();
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut spare: Vec<_> = files
        .filter(|file| !wanted.contains(&file.path()))
        .filter_map(|file| file.metadata().ok().map(|data| (file.path(), data)))
        .collect();
    spare.sort_by_key(|(_, data)| std::cmp::Reverse(data.modified().ok()));
    let mut size = 0;
    for (path, data) in spare {
        size += data.len();
        if size > spare_size {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Downloads a cover and scales it to at most `size` pixels. Blocking.
pub fn load(url: &str, size: u32) -> Result<Artwork> {
    if let Some(seed) = url.strip_prefix("demo:") {
        return Ok(from_image(&crate::demo::cover(seed, size)));
    }
    let bytes = fetch_image(url)?;
    let image = image::load_from_memory(&bytes).map_err(|e| Error::Other(e.to_string()))?;
    Ok(from_image(&image.thumbnail(size, size).into_rgb8()))
}

/// The middle of a picture file as a cover for Spotify, which wants a JPEG of
/// at most 256 kB. Blocking.
pub fn as_cover(file: &Path) -> std::result::Result<Vec<u8>, String> {
    const SIZE: u32 = 640;
    const MOST: usize = 250_000;
    let image = image::open(file).map_err(|e| format!("This picture cannot be used: {e}"))?;
    let filter = image::imageops::FilterType::Triangle;
    let image = image.resize_to_fill(SIZE, SIZE, filter).into_rgb8();
    for quality in [90, 75, 55, 35] {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality)
            .encode_image(&image)
            .map_err(|e| e.to_string())?;
        if jpeg.len() <= MOST {
            return Ok(jpeg);
        }
    }
    Err("This picture is too detailed for a cover".into())
}

/// The address of the same cover as large as it was handed in.
fn largest(url: &str) -> Option<String> {
    const SIZES: [&str; 3] = ["ab67616d0000b273", "ab67616d00001e02", "ab67616d00004851"];
    let size = SIZES.into_iter().find(|size| url.contains(size))?;
    Some(url.replace(size, "ab67616d000082c1"))
}

/// Saves a cover among the pictures of the user.
pub fn keep(c: &crate::Controller, app: &crate::App, url: Option<String>, name: &str) {
    let Some(url) = url else {
        app.set_notice("There is no cover to save".into());
        return;
    };
    app.set_notice("Saving the cover…".into());
    let name = spotiplayer_core::naming::sanitize_filename(name);
    let save = move || -> std::result::Result<String, String> {
        let bytes = match url.strip_prefix("demo:") {
            Some(seed) => {
                let mut jpeg = Vec::new();
                image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
                    .encode_image(&crate::demo::cover(seed, 640))
                    .map_err(|e| e.to_string())?;
                jpeg
            }
            // Not every cover is there in full size.
            None => match largest(&url).and_then(|url| fetch_image(&url).ok()) {
                Some(bytes) => bytes,
                None => fetch_image(&url).map_err(|e| e.to_string())?,
            },
        };
        let bytes = if bytes.starts_with(&[0xff, 0xd8]) {
            bytes
        } else {
            let image = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
                .encode_image(&image.into_rgb8())
                .map_err(|e| e.to_string())?;
            jpeg
        };
        crate::platform::save_picture(&bytes, &name)
    };
    c.worker.handle().blocking(save, |app, saved| match saved {
        Ok(place) => {
            app.set_notice(format!("Cover saved to {place}").into());
            crate::look::play(crate::Feel::Done);
        }
        Err(e) => {
            app.set_notice(Default::default());
            app.set_message(format!("The cover could not be saved: {e}").into());
        }
    });
}

/// Decodes a picture and cuts out a circle, which the software renderer cannot
/// do itself.
pub fn round(bytes: &[u8], size: u32) -> Result<SharedPixelBuffer<Rgba8Pixel>> {
    let image = image::load_from_memory(bytes).map_err(|e| Error::Other(e.to_string()))?;
    let filter = image::imageops::FilterType::Triangle;
    let mut image = image.resize_to_fill(size, size, filter).into_rgba8();
    let radius = size as f32 / 2.0;
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let distance = f32::hypot(x as f32 + 0.5 - radius, y as f32 + 0.5 - radius);
        let coverage = (radius - distance + 0.5).clamp(0.0, 1.0);
        pixel[3] = (f32::from(pixel[3]) * coverage) as u8;
    }
    Ok(SharedPixelBuffer::clone_from_slice(
        image.as_raw(),
        size,
        size,
    ))
}

fn from_image(image: &RgbImage) -> Artwork {
    Artwork {
        pixels: SharedPixelBuffer::clone_from_slice(image.as_raw(), image.width(), image.height()),
        tint: tint(image),
    }
}

/// The colour that stands out most, and not a mix of all: blue and orange
/// together would be mud. Pictures without colours stay grey.
pub fn tint(image: &RgbImage) -> Color {
    const HUES: usize = 24;
    // For each hue the sum of its pixels, and how colourful they are together.
    let mut hues = [([0.0f32; 3], 0.0f32); HUES];
    let mut all = [0.0f32; 3];
    for pixel in image.pixels() {
        let rgb = pixel.0.map(|channel| f32::from(channel) / 255.0);
        let (max, chroma) = chroma(rgb);
        for (total, channel) in all.iter_mut().zip(rgb) {
            *total += channel;
        }
        if chroma < 0.08 {
            continue;
        }
        let [r, g, b] = rgb;
        let hue = if max == r {
            ((g - b) / chroma).rem_euclid(6.0)
        } else if max == g {
            (b - r) / chroma + 2.0
        } else {
            (r - g) / chroma + 4.0
        };
        let (sum, weight) = &mut hues[(hue / 6.0 * HUES as f32) as usize % HUES];
        // A few bright pixels say more than many dull ones.
        let counts = chroma * chroma;
        for (total, channel) in sum.iter_mut().zip(rgb) {
            *total += channel * counts;
        }
        *weight += counts;
    }
    let pixels = f32::max(image.pixels().len() as f32, 1.0);
    let around = |hue: usize| [(hue + HUES - 1) % HUES, hue, (hue + 1) % HUES];
    let weight = |hue: usize| around(hue).iter().map(|hue| hues[*hue].1).sum::<f32>();
    let best = (0..HUES)
        .max_by(|a, b| weight(*a).total_cmp(&weight(*b)))
        .unwrap_or_default();
    let mut vivid = [0.0; 3];
    for hue in around(best) {
        for (total, channel) in vivid.iter_mut().zip(hues[hue].0) {
            *total += channel / f32::max(weight(best), f32::MIN_POSITIVE);
        }
    }
    let (max, chroma) = chroma(vivid);
    if chroma > 0.0 {
        // Dull colours become fuller, but none gets as full as paint.
        let saturation = chroma / max;
        let more = f32::max(saturation, f32::min(saturation * 1.35, 0.85)) / saturation;
        vivid = vivid.map(|channel| f32::max(max - (max - channel) * more, 0.0));
    }
    // A small logo does not colour a grey picture.
    let share = f32::min(weight(best) / pixels / 0.012, 1.0);
    let mixed: [f32; 3] =
        std::array::from_fn(|i| vivid[i] * share + all[i] / pixels * (1.0 - share));
    let [r, g, b] = readable(mixed).map(|channel| (channel * 255.0) as u8);
    Color::from_rgb_u8(r, g, b)
}

/// The brightest channel, and how far the darkest is from it.
fn chroma(rgb: [f32; 3]) -> (f32, f32) {
    let max = rgb.iter().copied().fold(0.0, f32::max);
    (max, max - rgb.iter().copied().fold(1.0, f32::min))
}

/// As bright as it can be with white text on it.
fn readable(rgb: [f32; 3]) -> [f32; 3] {
    const MOST: f32 = 0.16;
    let [r, g, b] = rgb.map(|channel| channel.powf(2.2));
    let light = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let brightest = rgb.iter().copied().fold(0.0, f32::max);
    if brightest == 0.0 {
        return rgb;
    }
    let scale = (MOST / light).powf(1.0 / 2.2).min(0.72 / brightest);
    // Dark covers get a little brighter.
    rgb.map(|channel| channel * scale.min(1.6))
}

/// Only the colors of a cover, for a background.
pub fn blurred(cover: &SharedPixelBuffer<Rgb8Pixel>) -> SharedPixelBuffer<Rgb8Pixel> {
    const SIZE: u32 = 48;
    let whole = RgbImage::from_raw(cover.width(), cover.height(), cover.as_bytes().to_vec());
    let whole = whole.unwrap_or_else(|| RgbImage::new(1, 1));
    let small = image::imageops::thumbnail(&whole, SIZE, SIZE);
    let blurred = image::imageops::blur(&small, 6.0);
    SharedPixelBuffer::clone_from_slice(blurred.as_raw(), SIZE, SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_covers() {
        let file = std::env::temp_dir().join(format!("cover-{}.png", std::process::id()));
        // Noise is the hardest to compress.
        let mut seed = 1_u32;
        let noise = RgbImage::from_fn(1200, 700, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            image::Rgb([(seed >> 24) as u8, (seed >> 16) as u8, (seed >> 20) as u8])
        });
        noise.save(&file).unwrap();
        let jpeg = as_cover(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert!(jpeg.len() <= 250_000);
        let cover = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((cover.width(), cover.height()), (640, 640));
        assert!(as_cover(&file).is_err());
    }

    #[test]
    fn profile_pictures_are_round() {
        let mut png = std::io::Cursor::new(Vec::new());
        RgbImage::from_pixel(30, 20, image::Rgb([9, 9, 9]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let round = round(png.get_ref(), 16).unwrap();
        assert_eq!((round.width(), round.height()), (16, 16));
        let alpha = |x: usize, y: usize| round.as_slice()[y * 16 + x].a;
        assert_eq!((alpha(0, 0), alpha(8, 8), alpha(8, 1)), (0, 255, 255));
    }

    #[test]
    fn tint_follows_the_colourful_part() {
        let image = RgbImage::from_fn(10, 10, |x, _| {
            image::Rgb(if x < 3 { [255, 0, 0] } else { [128, 128, 128] })
        });
        let color = tint(&image);
        assert!(color.red() > 2 * color.green());
        assert!(color.red() <= 184);
    }

    #[test]
    fn tint_is_one_colour_and_no_mix() {
        // Blue and orange on black.
        let image = RgbImage::from_fn(10, 10, |x, _| {
            image::Rgb(match x {
                0..=2 => [230, 130, 20],
                3..=4 => [40, 90, 200],
                _ => [8, 8, 10],
            })
        });
        let color = tint(&image);
        let (red, blue) = (u32::from(color.red()), u32::from(color.blue()));
        assert!(red > 4 * blue, "{color:?}");
        let grey = tint(&RgbImage::from_pixel(9, 9, image::Rgb([120, 120, 120])));
        assert_eq!((grey.red(), grey.green()), (grey.blue(), grey.blue()));
    }

    #[test]
    fn white_text_is_readable_on_every_tint() {
        for hue in [
            [255, 255, 0],
            [0, 255, 255],
            [255, 255, 255],
            [250, 160, 200],
        ] {
            let color = tint(&RgbImage::from_pixel(4, 4, image::Rgb(hue)));
            let part = |part: u8| (f32::from(part) / 255.0).powf(2.2);
            let light = 0.2126 * part(color.red())
                + 0.7152 * part(color.green())
                + 0.0722 * part(color.blue());
            assert!(1.05 / (light + 0.05) >= 4.5, "{color:?}");
        }
    }

    /// `TINT_OF=picture cargo test tint_of -- --ignored --nocapture`
    #[test]
    #[ignore = "shows the colour of a given picture"]
    fn tint_of() {
        let file = std::env::var("TINT_OF").unwrap();
        println!("{:?}", tint(&image::open(file).unwrap().into_rgb8()));
    }

    #[test]
    fn keeps_wanted_covers() {
        let dir = std::env::temp_dir().join(format!("spotiplayer-art-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for url in ["a", "b"] {
            let image = RgbImage::from_pixel(8, 8, image::Rgb([200, 0, 0]));
            image.save(cached(&dir, url, 8)).unwrap();
        }
        // Nothing is fetched, as "a" is not even an address.
        assert_eq!(load_cached(&dir, "a", 8).unwrap().pixels.width(), 8);
        tidy(&dir, &[("a".to_string(), 8)], 1_000_000);
        assert!(load_cached(&dir, "b", 8).is_ok());
        tidy(&dir, &[("a".to_string(), 8)], 0);
        assert!(load_cached(&dir, "a", 8).is_ok());
        assert!(load_cached(&dir, "b", 8).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn empty_image_does_not_panic() {
        assert_eq!(tint(&RgbImage::new(0, 0)), Color::from_rgb_u8(0, 0, 0));
    }
}
