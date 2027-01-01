use super::*;
use crate::client::KeyClaim;
use std::process::Command;
use std::sync::Mutex;

fn files_in(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn copies_with_progress_and_renames() {
    let dir = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let sink: EventSink = Arc::new(move |event| {
        if let Event::Progress { written, total, .. } = event {
            log.lock().unwrap().push((written, total));
        }
    });
    let data = vec![7u8; 600 * 1024];
    let part = PartFile::temporary(dir.path().join("a.part"));
    let total = data.len() as u64;
    let cancel = CancellationToken::new();
    let (file, start) = part.resume(total).unwrap();
    assert_eq!(start, 0);
    copy(&data[..], file, 0, total, &cancel, &sink).unwrap();
    assert_eq!(seen.lock().unwrap().last(), Some(&(total, total)));

    let target = dir.path().join("a.ogg");
    part.finish(&target).unwrap();
    assert_eq!(std::fs::read(target).unwrap(), data);
    assert_eq!(files_in(dir.path()), 1);
}

#[tokio::test]
async fn continues_an_unfinished_download() {
    let dir = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..900 * 1024).map(|i| (i % 251) as u8).collect();
    let total = data.len() as u64;
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let sink: EventSink = Arc::new(move |_| stop.cancel());
    let part = PartFile::open(dir.path(), "a").await.unwrap();
    let (file, start) = part.resume(total).unwrap();
    let result = copy(&data[..], file, start, total, &cancel, &sink);
    assert!(matches!(result, Err(Error::Cancelled)));

    // While it is in use, another one starts from the beginning.
    let other = PartFile::open(dir.path(), "a").await.unwrap();
    assert!(other.path != part.path);
    drop((part, other));
    assert_eq!(files_in(dir.path()), 1);

    let sink: EventSink = Arc::new(|_| {});
    let cancel = CancellationToken::new();
    let part = PartFile::open(dir.path(), "a").await.unwrap();
    let (file, start) = part.resume(total).unwrap();
    assert_eq!(start, PROGRESS_STEP - PART_OVERLAP);
    // The connection ends early.
    let short = &data[start as usize..total as usize - 1000];
    assert!(copy(short, file, start, total, &cancel, &sink).is_err());
    let (file, start) = part.resume(total).unwrap();
    assert_eq!(start, total - 1000 - PART_OVERLAP);
    let rest = &data[start as usize..];
    let written = copy(rest, file, start, total, &cancel, &sink).unwrap();
    assert_eq!(written, total);
    assert_eq!(std::fs::read(&part.path).unwrap(), data);
    // Another file of the same name cannot be continued.
    assert_eq!(part.resume(total - 1).unwrap().1, 0);
}

#[test]
fn removes_old_unfinished_downloads() {
    let dir = tempfile::tempdir().unwrap();
    let old = std::time::SystemTime::now() - 2 * PART_LIFETIME;
    for (name, time) in [
        ("new.part", None),
        ("old.part", Some(old)),
        ("song.ogg", Some(old)),
    ] {
        let file = File::create(dir.path().join(name)).unwrap();
        if let Some(time) = time {
            file.set_modified(time).unwrap();
        }
    }
    remove_old_parts(dir.path());
    assert_eq!(files_in(dir.path()), 2);
    assert!(!dir.path().join("old.part").exists());
}

#[test]
fn finds_known_tracks_without_spotify() {
    let job = Job {
        uri: SpotifyUri::from_uri("spotify:track:4cOdK2wGLETKBW3PvgPWqT").unwrap(),
        subdir: Some("Artist/Album".into()),
        numbered: true,
        cover_url: None,
    };
    let known = Known {
        title: "Song".into(),
        artist: "Band".into(),
        number: Some(3),
        ..Default::default()
    };
    let mut options = Options {
        format: FormatPreference::Ogg,
        quality: Quality::Best,
        write_tags: true,
        pace: None,
        existing: Some(Arc::new(|folder, base, ext, _| {
            Some(format!("{folder:?} {base}.{ext}"))
        })),
        lyrics: false,
        pattern: String::new(),
    };
    let offer = Offer::sample(1000);
    let find = |options: &Options| known.find(&job, &offer, options);
    let (folder, name) = find(&options).unwrap();
    assert_eq!(folder.as_deref(), Some("Artist/Album"));
    assert_eq!(name, "Some(\"Artist/Album\") 03. Band - Song.ogg");
    options.pattern = "{collection}/{title}".into();
    assert_eq!(find(&options).unwrap().0.as_deref(), Some("Album"));
    options.existing = None;
    assert!(find(&options).is_none());
}

fn sample_tags() -> TrackTags {
    TrackTags {
        title: "Title".into(),
        artist: "Artist".into(),
        album: "Album".into(),
        album_artist: "Various".into(),
        number: Some(3),
        disc: Some(1),
        cover: Some(b"\xff\xd8\xff\xe0fake".to_vec()),
        lyrics: Some("[00:01.00]La".into()),
        year: Some(1998),
        genre: Some("Jazz".into()),
        isrc: Some("DEAB19800001".into()),
    }
}

#[test]
fn tags_every_format() {
    use lofty::file::TaggedFileExt;
    use lofty::tag::Accessor;

    if Command::new("ffmpeg").arg("-version").output().is_err() {
        eprintln!("ffmpeg not found, skipping");
        return;
    }
    for ext in ["ogg", "mp3", "flac"] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join(format!("source.{ext}"));
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", "sine=d=1"])
            .args(["-ac", "2", "-strict", "-2"])
            .args(
                (ext == "ogg")
                    .then_some(["-c:a", "vorbis"])
                    .into_iter()
                    .flatten(),
            )
            .arg(&source)
            .status()
            .unwrap();
        assert!(made.success(), "{ext}");

        let part = PartFile::temporary(dir.path().join("x.part"));
        std::fs::rename(&source, &part.path).unwrap();
        let tagged = part.write_tags(sample_tags()).unwrap();
        drop(part);
        let part = tagged;
        let target = dir.path().join(format!("x.{ext}"));
        part.finish(&target).unwrap();

        let file = lofty::read_from_path(&target).unwrap();
        let tag = file.primary_tag().unwrap();
        assert_eq!(tag.title().as_deref(), Some("Title"), "{ext}");
        assert_eq!(tag.track(), Some(3), "{ext}");
        assert_eq!(tag.pictures().len(), 1, "{ext}");
        let lyrics = tag.get_string(&lofty::tag::ItemKey::Lyrics);
        assert_eq!(lyrics, Some("[00:01.00]La"), "{ext}");
        assert_eq!(tag.year(), Some(1998), "{ext}");
        assert_eq!(tag.genre().as_deref(), Some("Jazz"), "{ext}");
        let isrc = tag.get_string(&lofty::tag::ItemKey::Isrc);
        assert_eq!(isrc, Some("DEAB19800001"), "{ext}");
        let length = crate::tags::duration_ms(&target).unwrap();
        assert!(length.abs_diff(1000) < 200, "{ext}: {length} ms");
        assert_eq!(files_in(dir.path()), 1, "{ext}");
    }
}

#[test]
fn failed_tagging_keeps_the_audio() {
    let dir = tempfile::tempdir().unwrap();
    let part = PartFile::temporary(dir.path().join("x.part"));
    std::fs::write(&part.path, b"not audio").unwrap();
    assert!(part.write_tags(sample_tags()).is_err());
    assert_eq!(std::fs::read(&part.path).unwrap(), b"not audio");
    assert_eq!(files_in(dir.path()), 1);
}

#[test]
fn recognises_audio() {
    for head in [b"OggS", b"fLaC", b"ID3\x04", b"\xff\xfb\x90\x64"] {
        assert!(is_audio(head), "{head:?}");
    }
    for head in [b"\x8a\x12\x33\x01", b"\xff\x12\x33\x01", b"\0\0\0\0"] {
        assert!(!is_audio(head), "{head:?}");
    }
}

#[test]
fn stops_asking_for_genres() {
    let mut genres = Genres::default();
    for n in 1..MAX_GENRE_MISSES {
        genres.set(n.to_string(), None);
    }
    assert_eq!(genres.get("new"), None);
    genres.set("jazz".into(), Some("Jazz".into()));
    for n in 0..MAX_GENRE_MISSES {
        assert_eq!(genres.get("new"), None);
        genres.set(format!("b{n}"), None);
    }
    assert_eq!(genres.get("new"), Some(None));
    assert_eq!(genres.get("jazz"), Some(Some("Jazz".into())));
}

#[test]
fn stores_jobs_and_offers() {
    let json = r#"{"uri":"spotify:track:4cOdK2wGLETKBW3PvgPWqT","subdir":"A","numbered":true,"cover_url":null}"#;
    let job: Job = serde_json::from_str(json).unwrap();
    assert_eq!(serde_json::to_string(&job).unwrap(), json);
    assert!(serde_json::from_str::<Job>(&json.replace("spotify:", "")).is_err());
    let offer = Offer::sample(1000);
    let copy = serde_json::to_string(&offer).unwrap();
    let copy: Offer = serde_json::from_str(&copy).unwrap();
    assert_eq!(copy.formats, offer.formats);
}

#[test]
fn saves_the_cover_once() {
    use std::io::{Read, Write};
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/cover", server.local_addr().unwrap());
    std::thread::spawn(move || {
        // Answers a single request; another one would fail.
        let (mut stream, _) = server.accept().unwrap();
        let _ = stream.read(&mut [0; 4096]);
        let body = b"\x89PNG....";
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body).unwrap();
    });
    let dir = std::env::temp_dir().join(format!("spotiplayer-cover-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cache = CoverCache::default();
    assert_eq!(
        save_cover(&dir, &url, &cache).unwrap(),
        Some(dir.join("cover.png"))
    );
    // The file is there, so nothing is fetched again.
    assert_eq!(save_cover(&dir, &url, &cache).unwrap(), None);
    // The cache hands out the same bytes without asking the server again.
    assert_eq!(cache.get_or_fetch(&url).unwrap().len(), 8);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test(start_paused = true)]
async fn downloads_wait_for_the_player() {
    let claims: Arc<watch::Sender<usize>> = Arc::default();
    let cancel = CancellationToken::new();
    let soon = Duration::from_secs(1);
    let claim = || {
        claims.send_modify(|claims| *claims += 1);
        KeyClaim(claims.clone())
    };
    let (first, second) = (claim(), claim());
    let wait = || tokio::time::timeout(soon, wait_for_player(&claims, &cancel));
    assert!(wait().await.is_err());
    drop(first);
    assert!(wait().await.is_err());
    drop(second);
    assert!(wait().await.unwrap().is_ok());
    let _claim = claim();
    cancel.cancel();
    assert!(matches!(wait().await, Ok(Err(Error::Cancelled))));
}

#[tokio::test]
async fn stopping_ends_a_wait() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    // Would otherwise sit for the whole minute.
    assert!(sleep_or_cancel(Duration::from_secs(60), &cancel)
        .await
        .is_err());
    let cancel = CancellationToken::new();
    assert!(sleep_or_cancel(Duration::from_millis(1), &cancel)
        .await
        .is_ok());
}

#[test]
fn takes_the_file_of_another_list() {
    let mut options = Options {
        format: FormatPreference::Best,
        quality: Quality::default(),
        write_tags: true,
        pace: None,
        existing: Some(Arc::new(|_, _, _, _| None)),
        lyrics: true,
        pattern: String::new(),
    };
    let offer = Offer::sample(200_000);
    assert!(options.takes("flac", Some(&offer)));
    // There is a better one now.
    assert!(!options.takes("ogg", Some(&offer)));
    assert!(options.takes("ogg", None));
    options.format = FormatPreference::Ogg;
    assert!(options.takes("ogg", Some(&offer)) && !options.takes("flac", None));
    // The user wants each of them again.
    options.existing = None;
    assert!(!options.takes("ogg", Some(&offer)));
}
