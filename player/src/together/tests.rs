use super::*;

const RATE: u32 = 44_100;

/// Tells by its height which frame it is.
fn ramp(from: usize, count: usize) -> Vec<i16> {
    (from..from + count)
        .flat_map(|n| [(n % 20_000) as i16; 2])
        .collect()
}

/// Plays along for a while and returns by how many milliseconds the last
/// frames were off.
fn off(out_rate: u32, drift: f64, jitter: f64, begin: f64) -> f64 {
    let mut incoming = Incoming::default();
    let mut worst: f64 = 0.0;
    let mut sent = 0;
    let mut time = begin;
    let mut out = vec![[0f32; 2]; 480];
    for round in 0..3000 {
        // Half a second ahead.
        while (sent as f64) / f64::from(RATE) * 1e6 < time + 500_000.0 {
            let block = Block {
                time: sent as f64 * 1e6 / f64::from(RATE),
                rate: RATE,
                samples: ramp(sent, 441),
            };
            incoming.push(&block);
            sent += 441;
        }
        let noise = f64::from(round % 7 - 3) * jitter;
        incoming.render(&mut out, time + noise, out_rate);
        if round > 1500 {
            let frame = f64::from(out[0][0]) * 32768.0;
            let wanted = (time / 1e6 * f64::from(RATE)) % 20_000.0;
            if (100.0..19_000.0).contains(&wanted) {
                worst = worst.max((frame - wanted).abs() / f64::from(RATE) * 1000.0);
            }
        }
        time += out.len() as f64 / f64::from(out_rate) * 1e6 * (1.0 + drift);
    }
    worst
}

#[test]
fn does_not_believe_clocks_that_count_from_elsewhere() {
    let day = Duration::from_secs(86_400);
    assert_eq!(believable(day), Duration::ZERO);
    let bluetooth = Duration::from_millis(240);
    assert_eq!(believable(bluetooth), bluetooth);
}

#[test]
fn stays_in_time() {
    assert!(off(44_100, 0.0, 0.0, 0.0) < 0.1);
    // Other rates, crystals that are not exact and callbacks that are
    // late, and someone who comes later.
    assert!(off(48_000, 0.0001, 0.0, 0.0) < 0.5);
    assert!(off(48_000, -0.0001, 300.0, 3_210_000.0) < 1.5);
}

#[test]
fn waits_for_the_moment() {
    let mut incoming = Incoming::default();
    incoming.push(&Block {
        time: 1_000_000.0,
        rate: 1000,
        samples: vec![16_384; 200],
    });
    let mut out = vec![[0f32; 2]; 50];
    incoming.render(&mut out, 900_000.0, 1000);
    assert!(out.iter().all(|frame| frame[0] == 0.0));
    incoming.render(&mut out, 980_000.0, 1000);
    assert_eq!(out[19][0], 0.0);
    assert_eq!(out[20][0], 0.5);
}

#[test]
fn trusts_the_fastest_answer() {
    let mut offset = Offset::default();
    assert_eq!(offset.best(), None);
    offset.add(0.0, 5000.0, 9000.0);
    offset.add(10_000.0, 15_500.0, 11_000.0);
    assert_eq!(offset.best(), Some(5000.0));
}

#[test]
fn the_host_is_as_late_as_it_says() {
    let (sender, sent) = sync_channel(1000);
    let mut tap = Tap::new(sender, Lag::default());
    let (mut count, mut heard) = (0, Vec::new());
    for _ in 0..100 {
        let next = || {
            count += 1;
            Some((count as f32 / 100_000.0, 0.0))
        };
        tap.run(Duration::ZERO, 441, RATE, next, |frame| heard.push(frame.0));
    }
    let delay = (RATE * DELAY_MS / 1000) as usize;
    assert_eq!(heard[delay - 1], 0.0);
    assert_eq!(heard[delay], 1.0 / 100_000.0);
    assert!(tap.rings());
    let first = sent.try_recv();
    assert!(matches!(first, Ok(Sent::Sound(block)) if block.samples.len() == 882));
    tap.clear();
    assert!(!tap.rings());
    assert!(matches!(sent.try_iter().last(), Some(Sent::Silence)));
}

#[test]
fn bad_messages_do_no_harm() {
    assert!(Block::parse(b"").is_none());
    assert!(Block::parse(&[0; 12]).is_none());
    assert!(Block::parse(&[255; 40]).is_none());
    let block = Block {
        time: 7.0,
        rate: RATE,
        samples: vec![1, -2],
    };
    let again = Block::parse(&block.to_message()[5..]).unwrap();
    assert_eq!(
        (again.time, again.rate, again.samples),
        (7.0, RATE, vec![1, -2])
    );
}

#[test]
fn plays_over_the_network() {
    let (events, received) = std::sync::mpsc::channel();
    let from_host: OnGroupEvent = {
        let events = events.clone();
        Arc::new(move |event| drop(events.send(("host", event))))
    };
    let from_guest: OnGroupEvent = Arc::new(move |event| drop(events.send(("guest", event))));
    let port = 47_832;
    let (host, mut tap) = Host::start_at(port, "Kitchen", Lag::default(), from_host).unwrap();
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let found = find_at(address, None).unwrap();
    assert_eq!(found, [("Kitchen".to_string(), address)]);
    assert_eq!(find_at(address, Some(*OWN)).unwrap(), []);

    let shown = Shown {
        title: "Song".into(),
        ..Default::default()
    };
    host.show(&shown);
    std::thread::sleep(Duration::from_millis(400));
    let guest = Guesting::connect(address, "Bath", Lag::default(), from_guest).unwrap();
    let wait = |what: &str| loop {
        let (who, event) = received.recv_timeout(PATIENCE).expect(what);
        if who == what {
            return event;
        }
    };
    assert_eq!(wait("host"), GroupEvent::Devices(vec!["Bath".into()]));
    assert_eq!(wait("guest"), GroupEvent::Shown(shown));
    guest.wish(Wish::Seek(5));
    assert_eq!(wait("host"), GroupEvent::Wish(Wish::Seek(5)));

    // As a sound device does it, in real time.
    let mut count = 0usize;
    for _ in 0..60 {
        let next = || {
            count += 1;
            Some((((count - 1) % 20_000) as f32 / 32767.0, 0.0))
        };
        tap.run(Duration::ZERO, 441, RATE, next, |_| {});
        std::thread::sleep(Duration::from_millis(10));
    }
    // Both clocks are the same here, so the guest must find that, too.
    let offset = locked(&guest.along.offset).best().unwrap();
    assert!(offset.abs() < 2000.0, "{offset} µs");
    let incoming = locked(&guest.along.incoming);
    assert!(incoming.frames.len() > 441 * 50);
    let early = incoming.time - now_us();
    assert!((-700_000.0..500_000.0).contains(&early), "{early} µs");
    drop(incoming);
    drop(host);
    assert_eq!(wait("guest"), GroupEvent::Over);
}
