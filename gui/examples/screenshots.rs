//! Renders the UI with made-up sample data into PNG files, to check the
//! layout without an account: `cargo run --example screenshots -- <dir>`.

use std::path::PathBuf;
use std::time::Duration;

use slint::{Color, ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer};
use spotiplayer_app::{library, App, Track, TrackState};
use spotiplayer_core::Offer;

fn cover(seed: u32) -> Image {
    let size = 160;
    let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(size, size);
    for (i, pixel) in pixels.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (i as u32 % size, i as u32 / size);
        let ring = ((x * x + y * y) / (900 + seed * 300)) % 2 * 50;
        *pixel = Rgb8Pixel {
            r: (60 + seed * 47 % 130 + ring) as u8,
            g: (40 + seed * 83 % 120 + y / 4) as u8,
            b: (90 + seed * 29 % 100 + x / 4) as u8,
        };
    }
    Image::from_rgb8(pixels)
}

fn tracks() -> Vec<Track> {
    use TrackState::*;
    let rows = [
        ("Paper Lanterns", Done, "FLAC · 27.4 MB", 1.0),
        ("Slow Tide", Done, "FLAC · 31.0 MB", 1.0),
        ("Glass Harbour", Active, "11.8 MB / 24.6 MB", 0.48),
        (
            "An Unusually Long Track Title That Has To Be Cut",
            Failed,
            "Not available",
            0.0,
        ),
        ("Northbound", Cancelled, "Stopped", 0.0),
        ("Lowlands", Waiting, "Waiting", 0.0),
        ("Seventh Floor", Idle, "", 0.0),
        ("Morning Static", Idle, "", 0.0),
    ];
    rows.into_iter()
        .enumerate()
        .map(|(i, (title, state, detail, progress))| Track {
            id: 100 + i as i32,
            number: i as i32 + 1,
            cover: cover(0),
            title: title.into(),
            artist: "The Sample Band".into(),
            album: "Example Album".into(),
            duration: "3:42".into(),
            state,
            detail: detail.into(),
            progress,
            ..Default::default()
        })
        .collect()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    let app = App::new()?;
    library::attach(&app);
    let sample = [
        (
            2,
            "Night Drive",
            "",
            "Playlist",
            "50 songs",
            Color::from_rgb_u8(40, 90, 120),
        ),
        (
            3,
            "Quiet Rooms",
            "Ida Example",
            "Album",
            "9 songs",
            Color::from_rgb_u8(110, 70, 50),
        ),
        (
            4,
            "Harbour Lights",
            "North Quay",
            "Track",
            "",
            Color::from_rgb_u8(60, 110, 70),
        ),
        (
            5,
            "Focus",
            "",
            "Playlist",
            "120 songs",
            Color::from_rgb_u8(90, 60, 120),
        ),
        (
            1,
            "Example Album",
            "The Sample Band",
            "Album",
            "8 songs",
            Color::from_rgb_u8(122, 72, 130),
        ),
    ];
    for (id, title, artist, kind, info, tint) in sample {
        library::add(&app, id, title);
        library::update(&app, id, |c| {
            c.artist = artist.into();
            c.kind = kind.into();
            c.info = info.into();
            c.tint = tint;
            c.cover = cover(id as u32 - 1);
            c.loading = false;
        });
    }
    library::set_tracks(&app, 1, tracks());
    for id in 100..108 {
        library::set_offer(&app, id, Offer::sample(222_000));
    }
    library::set_tracks(
        &app,
        3,
        vec![Track {
            id: 200,
            state: TrackState::Done,
            ..Default::default()
        }],
    );
    library::open(&app, 1);
    app.set_output("/home/me/Music/spotidownloader".into());
    app.set_write_tags(true);
    app.set_skip_existing(true);
    app.set_playlist_file(true);
    app.set_lyrics(true);
    app.set_notify(true);
    app.set_pattern_hint("Example: Playlist/Artist - Title.ogg".into());
    app.set_version(env!("CARGO_PKG_VERSION").into());
    app.set_log("Connected to Spotify\nDownloading: The Sample Band - Glass Harbour.flac\n".into());
    app.show()?;

    let weak = app.as_weak();
    slint::spawn_local(async move {
        let app = weak.unwrap();
        let pause = || {
            let (sender, receiver) = tokio::sync::oneshot::channel();
            slint::Timer::single_shot(Duration::from_millis(700), move || {
                let _ = sender.send(());
            });
            receiver
        };
        let sizes = [("desktop", 1280.0, 800.0), ("phone", 390.0, 800.0)];
        for (theme, design) in [(2, ""), (1, "-light")] {
            app.global::<spotiplayer_app::Look>().set_theme(theme);
            for (name, width, height) in sizes {
                type Show = fn(&App);
                let pages: [(&str, Show); 4] = [
                    ("home", |app| app.invoke_show_home()),
                    ("album", |app| app.invoke_show_collection()),
                    ("library", |app| app.invoke_show_library()),
                    ("settings", |app| app.invoke_show_settings()),
                ];
                for (title, show) in pages {
                    // Tall enough for the whole page.
                    let height = if title == "settings" { 1200.0 } else { height };
                    app.window()
                        .set_size(slint::LogicalSize::new(width, height));
                    show(&app);
                    let _ = pause().await;
                    let shot = app.window().take_snapshot().expect("no snapshot");
                    let path = dir.join(format!("{name}-{title}{design}.png"));
                    image::save_buffer(
                        &path,
                        shot.as_bytes(),
                        shot.width(),
                        shot.height(),
                        image::ColorType::Rgba8,
                    )
                    .expect("cannot write the screenshot");
                    println!("{}", path.display());
                }
            }
        }
        let _ = slint::quit_event_loop();
    })?;
    slint::run_event_loop()?;
    Ok(())
}
