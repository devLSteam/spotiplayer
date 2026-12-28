use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use image::RgbImage;
use slint::{Color, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};
use spotidownloader_core::{fetch_image, Error, Result};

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
    let name = spotidownloader_core::naming::sanitize_filename(name);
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

/// Average colour, with colourful pixels counting more than grey ones.
pub fn tint(image: &RgbImage) -> Color {
    let mut sum = [0.0f32; 3];
    let mut weights = 0.0;
    for pixel in image.pixels() {
        let rgb = pixel.0.map(f32::from);
        let max = rgb.iter().copied().fold(0.0, f32::max);
        let min = rgb.iter().copied().fold(255.0, f32::min);
        let weight = 1.0 + (max - min);
        weights += weight;
        for (total, channel) in sum.iter_mut().zip(rgb) {
            *total += channel * weight;
        }
    }
    let average = sum.map(|total| total / f32::max(weights, 1.0));
    let brightest = average.iter().copied().fold(1.0, f32::max);
    let scale = f32::min(1.0, 130.0 / brightest);
    let [r, g, b] = average.map(|channel| (channel * scale) as u8);
    Color::from_rgb_u8(r, g, b)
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
        assert!(color.red() <= 130);
    }

    #[test]
    fn keeps_wanted_covers() {
        let dir = std::env::temp_dir().join(format!("spotidownloader-art-{}", std::process::id()));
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
