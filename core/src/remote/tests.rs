use super::*;
use std::sync::Mutex;

struct Side {
    desks: Desks,
    events: Receiver<Event>,
}

fn side(device: &str, folder: &std::path::Path) -> Side {
    let (sender, events) = channel();
    let sender = Mutex::new(sender);
    let event = move |event| drop(sender.lock().unwrap().send(event));
    let path = folder.join(device);
    let mut desks = desks(device, device, Secret::new(path), Arc::new(event));
    desks.read(Instant::now());
    Side { desks, events }
}

impl Side {
    fn events(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }
}

/// Both hear everything until nobody says anything more.
fn talk(one: &mut Side, two: &mut Side, now: Instant) -> Vec<Value> {
    let mut all = Vec::new();
    loop {
        one.desks.tick(now);
        two.desks.tick(now);
        let said: Vec<Value> = one
            .desks
            .out
            .drain(..)
            .chain(two.desks.out.drain(..))
            .collect();
        if said.is_empty() {
            return all;
        }
        for what in &said {
            one.desks.heard(what, now);
            two.desks.heard(what, now);
        }
        all.extend(said);
    }
}

fn code(side: &Side) -> String {
    let code = side.events().into_iter().find_map(|event| match event {
        Event::Code { code, .. } => Some(code),
        _ => None,
    });
    code.expect("shows a code")
}

fn pair(phone: &mut Side, computer: &mut Side, now: Instant) {
    computer.desks.host = true;
    phone.desks.ask(Ask::Reach("computer".into()), now);
    talk(phone, computer, now);
    assert_eq!(phone.events(), [Event::NeedsCode]);
    phone.desks.pair(&code(computer));
    talk(phone, computer, now);
    assert!(computer.events().contains(&Event::Came("phone".into())));
    assert_eq!(phone.events(), [Event::Shown(Box::default())]);
}

#[test]
fn pairs_once_and_works_the_other() {
    let folder = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let mut phone = side("phone", folder.path());
    let mut computer = side("computer", folder.path());
    pair(&mut phone, &mut computer, now);

    phone.desks.ask(Ask::Order(Order::Next), now);
    let said = talk(&mut phone, &mut computer, now);
    assert_eq!(computer.events(), [Event::Order(Order::Next)]);
    // Nobody can read or repeat it.
    assert!(!said[0].to_string().contains("next"));
    computer.desks.heard(&said[0], now);
    assert!(computer.events().is_empty());

    let song = Shown {
        title: "Song".into(),
        ..Default::default()
    };
    computer.desks.ask(Ask::Show(Box::new(song.clone())), now);
    let later = now + Duration::from_secs(1);
    talk(&mut phone, &mut computer, later);
    assert_eq!(phone.events(), [Event::Shown(Box::new(song))]);

    // Both keep the key.
    phone.desks.ask(Ask::Leave, later);
    talk(&mut phone, &mut computer, later);
    assert_eq!(computer.events(), [Event::Empty]);
    let mut phone = side("phone", folder.path());
    let mut computer = side("computer", folder.path());
    computer.desks.host = true;
    phone.desks.ask(Ask::Reach("computer".into()), later);
    talk(&mut phone, &mut computer, later);
    assert_eq!(computer.events(), [Event::Came("phone".into())]);

    // It has to be paired again if only one of them forgot it.
    computer.desks.ask(Ask::Forget, later);
    computer.events();
    phone.events();
    phone.desks.ask(Ask::Reach("computer".into()), later);
    talk(&mut phone, &mut computer, later);
    assert_eq!(phone.events(), [Event::NeedsCode]);
    assert_eq!(code(&computer).len(), 6);
}

#[test]
fn a_wrong_code_ends_the_code() {
    let folder = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let mut phone = side("phone", folder.path());
    let mut computer = side("computer", folder.path());
    computer.desks.host = true;
    phone.desks.ask(Ask::Reach("computer".into()), now);
    talk(&mut phone, &mut computer, now);
    let mut tries = 0;
    phone.events();
    loop {
        let right = code(&computer);
        let wrong = if right == "000000" {
            "000001"
        } else {
            "000000"
        };
        phone.desks.pair(wrong);
        talk(&mut phone, &mut computer, now);
        tries += 1;
        if phone.events() == [Event::Left] {
            break;
        }
    }
    assert_eq!(tries, MOST_CODES);
    assert!(computer.desks.partners.is_empty());
    // Not even with a new start.
    phone.desks.ask(Ask::Reach("computer".into()), now);
    talk(&mut phone, &mut computer, now);
    assert_eq!(phone.events(), [Event::Left]);
}

#[test]
fn a_key_is_needed() {
    let folder = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let mut phone = side("phone", folder.path());
    let mut computer = side("computer", folder.path());
    pair(&mut phone, &mut computer, now);
    // Somebody who is in the account, but has only its name.
    let elsewhere = tempfile::tempdir().unwrap();
    let mut thief = side("phone", elsewhere.path());
    let partner = Partner {
        name: String::new(),
        key: random(),
    };
    thief.desks.partners.insert("computer".into(), partner);
    thief.desks.ask(Ask::Reach("computer".into()), now);
    thief.desks.ask(Ask::Order(Order::Next), now);
    talk(&mut thief, &mut computer, now);
    assert!(!computer.events().contains(&Event::Order(Order::Next)));
    assert_eq!(thief.events(), [Event::NeedsCode]);
}

#[test]
fn notices_silence() {
    let folder = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let mut phone = side("phone", folder.path());
    let mut computer = side("computer", folder.path());
    pair(&mut phone, &mut computer, now);
    for second in (0..60).step_by(3) {
        talk(&mut phone, &mut computer, now + Duration::from_secs(second));
    }
    assert!(!phone.events().contains(&Event::Left));
    assert!(!computer.events().contains(&Event::Empty));
    let later = now + Duration::from_secs(90);
    phone.desks.tick(later);
    computer.desks.tick(later);
    assert_eq!(phone.events(), [Event::Left]);
    assert_eq!(computer.events(), [Event::Empty]);
}

#[test]
fn keeps_every_pad_but_not_every_move() {
    let desk = |filter, echo| {
        let mut desk = Desk {
            filter,
            ..Default::default()
        };
        desk.pads[0] = echo;
        Order::Desk(desk)
    };
    let orders = vec![
        desk(0.1, false),
        desk(0.2, false),
        desk(0.2, true),
        desk(0.2, false),
    ];
    let kept = latest(orders);
    assert_eq!(kept, [desk(0.2, false), desk(0.2, true), desk(0.2, false)]);
}
