use std::sync::Mutex;

use super::*;
use crate::files::Media;

fn item(n: u32, seconds: u32) -> Item {
    Item {
        uri: format!("tone:{n}"),
        title: n.to_string(),
        duration_ms: seconds * 1000,
        file: Some(format!("{n}:{seconds}")),
        ..Default::default()
    }
}

type Shown = Arc<Mutex<Vec<(Instant, Snapshot)>>>;

/// Plays made-up songs of some seconds in a list that is mixed.
fn play(seconds: &[u32]) -> (Engine, Shown) {
    let shown = Shown::default();
    let hooks = Hooks {
        connect: Box::new(|| Box::pin(async { Err("offline".into()) })),
        open: Arc::new(|file, _| {
            let (seed, seconds) = file.split_once(':').unwrap();
            Ok(Media::Tone {
                seed: seed.parse().unwrap(),
                duration_ms: seconds.parse::<u32>().unwrap() * 1000,
            })
        }),
        lend: Arc::new(|_, _| Err(std::io::ErrorKind::PermissionDenied.into())),
        streaming: Box::new(|| Streaming {
            kbps: 320,
            normalise: false,
        }),
        event: Box::new({
            let shown = shown.clone();
            move |event| {
                if let Event::Changed(snapshot) = event {
                    shown.lock().unwrap().push((Instant::now(), *snapshot));
                }
            }
        }),
    };
    let engine = Engine::start(&tokio::runtime::Handle::current(), hooks);
    let context = Context {
        uri: "list".into(),
        ..Default::default()
    };
    engine.set_mix(Some(Mix {
        context: context.uri.clone(),
        ..Default::default()
    }));
    engine.send(Command::Open {
        context,
        items: (0..).zip(seconds).map(|(n, s)| item(n, *s)).collect(),
        start: Some(0),
        position_ms: 0,
    });
    (engine, shown)
}

fn last(shown: &Shown) -> Snapshot {
    shown.lock().unwrap().last().unwrap().1.clone()
}

/// When this one began to be heard, after the first of all.
fn began(shown: &Shown, title: &str) -> Option<f32> {
    let shown = shown.lock().unwrap();
    let at = |title: &str| {
        let is = |s: &Snapshot| {
            s.status == Status::Playing && s.item.as_ref().is_some_and(|i| i.title == title)
        };
        shown.iter().find(|(_, s)| is(s)).map(|(at, _)| *at)
    };
    Some((at(title)? - at("0")?).as_secs_f32())
}

async fn wait(seconds: f32) {
    tokio::time::sleep(Duration::from_secs_f32(seconds)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_the_next_song_when_it_is_heard() {
    let (engine, shown) = play(&[18, 20, 20]);
    wait(4.0).await;
    // The next one is loaded long since.
    assert_eq!(last(&shown).item.unwrap().title, "0");
    engine.send(Command::Pause);
    wait(1.0).await;
    assert_eq!(last(&shown).status, Status::Paused);
    engine.send(Command::Play);
    wait(12.0).await;
    // 18 seconds, of which up to 5 are mixed, and the pause.
    let at = began(&shown, "1").unwrap();
    assert!((10.0..15.5).contains(&at), "{at}");
    let now = last(&shown);
    assert_eq!(
        (now.item.unwrap().title.as_str(), now.status),
        ("1", Status::Playing)
    );
    assert!(now.position_ms < 4000, "{}", now.position_ms);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_song_may_follow_after_all() {
    let (engine, shown) = play(&[18, 20, 20]);
    wait(3.0).await;
    engine.send(Command::Enqueue(vec![item(7, 20)]));
    wait(1.0).await;
    let now = last(&shown);
    assert_eq!(
        (now.item.unwrap().title.as_str(), now.status),
        ("0", Status::Playing)
    );
    wait(14.5).await;
    let at = began(&shown, "7").unwrap();
    assert!((9.0..18.5).contains(&at), "{at}");
    assert_eq!(began(&shown, "1"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn seeks_and_skips_while_the_next_song_waits() {
    let (engine, shown) = play(&[18, 20, 20]);
    wait(3.0).await;
    let before = shown.lock().unwrap().len();
    engine.send(Command::Seek(1000));
    // Slow while all tests run.
    while shown.lock().unwrap().len() < before + 3 {
        wait(0.05).await;
    }
    let now = last(&shown);
    assert_eq!(
        (now.item.unwrap().title.as_str(), now.status),
        ("0", Status::Playing)
    );
    assert!(
        (900..1600).contains(&now.position_ms),
        "{}",
        now.position_ms
    );
    wait(1.0).await;
    engine.send(Command::Next);
    wait(1.0).await;
    assert_eq!(last(&shown).item.unwrap().title, "1");
    // The last one has nothing to be mixed with.
    engine.send(Command::JumpTo(0));
    engine.send(Command::Seek(17_000));
    wait(4.5).await;
    let now = last(&shown);
    assert_eq!(
        (now.item.unwrap().title.as_str(), now.status),
        ("2", Status::Paused)
    );
}
