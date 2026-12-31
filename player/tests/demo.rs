//! Runs the engine with made-up tones. Needs a sound device, so it only runs
//! when asked for: `cargo test -p spotiplayer-player -- --ignored`.

use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use spotiplayer_player::*;

fn wait(events: &Receiver<Event>, what: &str, found: impl Fn(&Event) -> bool) -> Event {
    let end = Instant::now() + Duration::from_secs(10);
    while let Ok(event) = events.recv_timeout(end.saturating_duration_since(Instant::now())) {
        if found(&event) {
            return event;
        }
    }
    panic!("never happened: {what}");
}

fn playing(title: &'static str) -> impl Fn(&Event) -> bool {
    move |event| match event {
        Event::Changed(now) => {
            now.status == Status::Playing && now.item.as_ref().is_some_and(|i| i.title == title)
        }
        _ => false,
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a sound device"]
async fn plays_pauses_and_goes_on() {
    let (sender, events) = channel();
    let engine = Engine::start(
        &tokio::runtime::Handle::current(),
        Hooks {
            connect: Box::new(|| Box::pin(async { Err("offline".to_string()) })),
            open: std::sync::Arc::new(|file: &str, _| match file.strip_prefix("demo:") {
                Some(seed) => Ok(Media::Tone {
                    seed: seed.parse().unwrap(),
                    duration_ms: 2000,
                }),
                None => Err(std::io::ErrorKind::NotFound.into()),
            }),
            lend: std::sync::Arc::new(|_, _| Err(std::io::ErrorKind::PermissionDenied.into())),
            streaming: Box::new(|| Streaming {
                kbps: 320,
                normalise: true,
            }),
            event: Box::new(move |event| drop(sender.send(event))),
        },
    );
    let item = |n: u32| Item {
        uri: format!("demo:{n}"),
        title: n.to_string(),
        duration_ms: 2000,
        file: Some(format!("demo:{n}")),
        ..Default::default()
    };
    engine.send(Command::Open {
        context: Context::default(),
        items: vec![item(1), item(2)],
        start: Some(0),
        position_ms: 0,
    });
    wait(&events, "start", playing("1"));
    let begin = Instant::now();
    // In real time, so the sound really goes out. Some devices add seconds.
    wait(&events, "next", playing("2"));
    let took = begin.elapsed().as_millis();
    assert!((1200..6000).contains(&took), "{took} ms");

    engine.send(Command::Pause);
    let paused =
        |event: &Event| matches!(event, Event::Changed(now) if now.status == Status::Paused);
    wait(&events, "pause", paused);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!events.try_iter().any(|e| matches!(e, Event::Error(_))));
    engine.send(Command::Play);
    wait(&events, "going on", playing("2"));
    // The user may be quicker than the source. Only the last place counts.
    for to in [900, 100, 700] {
        engine.send(Command::Seek(to));
    }
    let there = wait(
        &events,
        "seeking",
        |event| matches!(event, Event::Changed(now) if now.status == Status::Loading && now.position_ms == 700),
    );
    drop(there);
    match wait(&events, "going on there", |_| true) {
        Event::Changed(now) => {
            assert_eq!(now.status, Status::Playing);
            assert!((600..900).contains(&now.position_ms), "{}", now.position_ms);
        }
        _ => panic!("something else happened"),
    }
    engine.send(Command::Seek(1500));
    let end = |event: &Event| matches!(event, Event::Changed(now) if now.status == Status::Paused && now.position_ms == 0);
    wait(&events, "end", end);

    // The next song starts while this one ends, except on an album.
    engine.set_crossfade(600);
    let on = |n: u32, album: &str| Item {
        album: album.into(),
        ..item(n)
    };
    let mut times = Vec::new();
    // The first round also waits for the sound device to open.
    for (first, second) in [("A", "B"), ("A", "B"), ("A", "A")] {
        engine.send(Command::Open {
            context: Context::default(),
            items: vec![on(1, first), on(2, second)],
            start: Some(0),
            position_ms: 0,
        });
        wait(&events, "start", playing("1"));
        let begin = Instant::now();
        wait(&events, "next", playing("2"));
        times.push(begin.elapsed().as_millis());
    }
    assert!(times[1] + 400 < times[2], "{times:?} ms");
    // The end can be paused, too.
    engine.send(Command::Seek(1900));
    tokio::time::sleep(Duration::from_millis(100)).await;
    engine.send(Command::Pause);
    wait(&events, "pause", paused);
    engine.send(Command::Play);
    wait(&events, "end", end);
    engine.set_crossfade(0);

    // Without a connection, what is not downloaded gives an error.
    engine.send(Command::Open {
        context: Context::default(),
        items: vec![Item {
            uri: "spotify:track:4uLU6hMCjMI75M1A2tKUQC".into(),
            ..Default::default()
        }],
        start: None,
        position_ms: 0,
    });
    wait(
        &events,
        "error",
        |e| matches!(e, Event::Error(text) if text == "offline"),
    );
}
