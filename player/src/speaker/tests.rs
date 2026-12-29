use std::collections::BTreeMap;

use super::*;
use crate::beats::tests::song;
use crate::mix::{choose, Kind, Song, Transition};

/// What each speaker has played, on the left.
pub static HEARD: Mutex<BTreeMap<usize, Vec<f32>>> = Mutex::new(BTreeMap::new());

impl Speaker {
    pub fn heard(&self) -> Vec<f32> {
        let heard = HEARD.lock().unwrap();
        let heard = heard.get(&(Arc::as_ptr(&self.shared) as usize));
        heard.cloned().unwrap_or_default()
    }
}

#[test]
fn converts_the_rate() {
    let mut buffer = Buffer {
        rate: 48_000,
        ..Default::default()
    };
    let second: Vec<f32> = (0..88_200).map(|_| 0.5).collect();
    // In parts, as it arrives.
    second
        .chunks(1000)
        .for_each(|part| buffer.push(part, 44_100));
    assert!(buffer.samples.len().abs_diff(96_000) <= 4);
    assert!(buffer
        .samples
        .iter()
        .skip(4)
        .all(|s| (s - 0.5).abs() < 1e-6));
}

#[test]
fn mixes_the_end_with_the_start() {
    let mut buffer = Buffer {
        rate: 1000,
        ahead_ms: 1000,
        ..Default::default()
    };
    buffer.push(&[0.5; 3000], 1000);
    assert_eq!(buffer.waiting(), 3000);
    buffer.begins = true;
    // Nothing of the new track is there yet.
    assert_eq!(buffer.waiting(), 0);
    buffer.push(&[0.5; 1000], 1000);
    assert_eq!((buffer.samples.len(), buffer.waiting()), (3000, 2000));
    // Heard in the meantime.
    (0..100).for_each(|_| _ = buffer.take());
    assert_eq!(buffer.waiting(), 1800);
    buffer.push(&[0.5; 1500], 1000);
    assert!(buffer.fade.is_none());
    assert_eq!((buffer.samples.len(), buffer.waiting()), (3300, 3300));
    let sound: Vec<f32> = buffer.samples.into();
    // Before, in the middle and after.
    assert_eq!(sound[700], 0.5);
    assert!((sound[1800] - 0.5 * 2f32.sqrt()).abs() < 0.01);
    assert!((sound[3000] - 0.5).abs() < 1e-3);
    assert!(sound.iter().all(|s| (0.49..0.72).contains(s)));
}

#[test]
fn fades_even_if_the_next_track_is_late() {
    let mut buffer = Buffer {
        rate: 1000,
        ahead_ms: 1000,
        ..Default::default()
    };
    buffer.push(&[0.5; 400], 1000);
    buffer.begins = true;
    (0..150).for_each(|_| _ = buffer.take());
    buffer.push(&[0.5; 1000], 1000);
    assert_eq!(buffer.samples.len(), 1000);
    assert!(buffer.fade.is_none());
}

const RATE: u32 = 44_100;

/// Clicks of this height at this tempo, with some silence before and after.
fn clicks(bpm: f32, hertz: f32, seconds: f32, silence: f32) -> Vec<f32> {
    let frames = |seconds: f32| (seconds * RATE as f32) as usize;
    let mut samples = vec![0.0; frames(silence) * 2];
    samples.extend((0..frames(seconds)).flat_map(|frame| {
        let time = frame as f32 / RATE as f32;
        let since = (time * bpm / 60.0).fract() * 60.0 / bpm;
        [(time * hertz * std::f32::consts::TAU).sin() * (-since * 60.0).exp() * 0.8; 2]
    }));
    samples.extend(vec![0.0; frames(silence) * 2]);
    samples
}

fn mixed(kind: Kind, bpm: (f32, f32), a: &[f32], b: &[f32]) -> (Vec<f32>, usize, Entry) {
    let song = |bpm| Song {
        bpm,
        ..Default::default()
    };
    let transition = Transition { kind, bars: 0 };
    let plan = choose(transition, &song(bpm.0), &song(bpm.1), false);
    let speaker = Speaker::new(Arc::default(), |_| {});
    set_rate(&mut speaker.shared.buffer(), RATE);
    speaker.set_ahead(100_000);
    // As it is when the old track ends.
    let kept = plan.ahead_ms() as usize * RATE as usize / 1000 * 2;
    let a = &a[a.len().saturating_sub(kept)..];
    a.chunks(2048)
        .for_each(|part| _ = speaker.write(part, RATE));
    speaker.mix(plan);
    assert!(matches!(speaker.begins(), Begins::Unknown(1..)));
    b.chunks(2048)
        .for_each(|part| _ = speaker.write(part, RATE));
    let mut buffer = speaker.shared.buffer();
    assert!(buffer.mix.is_none(), "the mix is not over");
    assert_eq!(buffer.waiting(), buffer.samples.len());
    let sound = std::mem::take(&mut buffer.samples).into();
    (sound, buffer.starts, buffer.entry)
}

/// When the clicks of this height begin, in milliseconds.
fn onsets(sound: &[f32], hertz: f32) -> Vec<f32> {
    let step = RATE as usize / 1000;
    let ms = |n: usize| (n * step) as f32 * 1000.0 / RATE as f32;
    let levels: Vec<f32> = sound
        .chunks(step * 2)
        .enumerate()
        .map(|(block, part)| {
            let (mut x, mut y) = (0.0, 0.0);
            for (n, frame) in part.chunks(2).enumerate() {
                let time = (block * step + n) as f32 / RATE as f32;
                let (sin, cos) = (time * hertz * std::f32::consts::TAU).sin_cos();
                (x, y) = (x + frame[0] * cos, y + frame[0] * sin);
            }
            x.hypot(y) / step as f32
        })
        .collect();
    (3..levels.len() - 3)
        .filter(|n| levels[*n] > 0.02)
        .filter(|n| levels[*n] > 2.0 * levels[n - 2] && levels[n + 1] >= levels[*n] * 0.8)
        .fold(Vec::new(), |mut found, n| {
            if found.last().is_none_or(|last| ms(n) - last > 150.0) {
                found.push(ms(n));
            }
            found
        })
}

#[test]
fn beats_meet_in_the_mix() {
    for (a, b) in [
        (120.0, 124.0),
        (120.0, 120.5),
        (128.0, 119.0),
        (87.0, 172.0),
        (140.0, 72.0),
        (100.0, 100.0),
    ] {
        // Spotify's tempos are rounded, and some are not known at all.
        for known in [(a + 0.2, b - 0.2), (0.0, 0.0)] {
            if known.0 == 0.0 && (a / b > 1.5 || b / a > 1.5) {
                continue;
            }
            let name = format!("{a} {b} {known:?}");
            let old = clicks(a, 1000.0, 40.0, 1.3);
            let new = clicks(b, 3000.0, 40.0, 0.7);
            let (sound, start, entry) = mixed(Kind::Auto, known, &old, &new);
            assert!(entry.length_ms > 5000, "{name}: {entry:?}");
            assert!((500..750).contains(&entry.skip_ms), "{name}: {entry:?}");
            let start = start as f32 / 2.0 * 1000.0 / RATE as f32;
            let (first, second) = (onsets(&sound, 1000.0), onsets(&sound, 3000.0));
            let beat = 60_000.0 / a.max(b);
            let mut count = 0;
            let mut most = 0f32;
            let end = first.last().unwrap() + 10.0;
            for at in second.iter().filter(|at| (start..end).contains(*at)) {
                let off = first.iter().map(|other| (at - other) / beat);
                let off = off.map(|off| (off - off.round()) * beat);
                let off = off.min_by(|a, b| a.abs().total_cmp(&b.abs())).unwrap();
                most = most.max(off.abs());
                count += 1;
            }
            println!("{name}: {most} ms at most in {count} beats, {entry:?}");
            assert!(count >= 6, "{name}: {count}");
            assert!(most < 15.0, "{name}: {most}");
            // Its own tempo again afterwards.
            let after = &second[second.len() - 8..];
            let own = (after[7] - after[0]) / 7.0;
            assert!((own - 60_000.0 / b).abs() < 0.5, "{name}: {own}");
            assert!(sound.iter().all(|s| s.abs() <= 1.0));
        }
    }
}

fn loudness(sound: &[f32]) -> Vec<f32> {
    let (parts, _) = sound.as_chunks::<{ RATE as usize * 2 }>();
    parts
        .iter()
        .map(|part| (part.iter().map(|s| s * s).sum::<f32>() / part.len() as f32).sqrt())
        .collect()
}

#[test]
fn stays_as_loud_as_it_was() {
    let old = song(120.0, 40.0, RATE);
    let new = song(123.0, 40.0, RATE);
    for kind in [
        Kind::Auto,
        Kind::Fade,
        Kind::Rise,
        Kind::Echo,
        Kind::Cut,
        Kind::None,
    ] {
        let (sound, start, entry) = mixed(kind, (120.0, 123.0), &old, &new);
        let usual = loudness(&new);
        let usual = usual.iter().sum::<f32>() / usual.len() as f32;
        let levels = loudness(&sound);
        let range = levels.iter().fold((f32::MAX, 0f32), |(low, high), level| {
            (low.min(*level / usual), high.max(*level / usual))
        });
        println!("{kind:?}: {range:?} at {start}, {entry:?}");
        // Within 3 dB.
        assert!(range.0 > 0.7 && range.1 < 1.42, "{kind:?}: {levels:?}");
        assert!(sound.iter().all(|s| s.abs() <= 1.0));
        // Nothing is lost of songs that stay as they are.
        if kind == Kind::None {
            assert_eq!(&sound[start..], &new[..]);
            assert_eq!(&sound[..start], &old[old.len() - start..]);
        }
    }
}

#[test]
fn songs_without_a_beat_fade() {
    let old: Vec<f32> = (0..RATE * 30)
        .flat_map(|n| [(n as f32 * 0.05).sin() * 0.3; 2])
        .collect();
    let new = clicks(120.0, 1000.0, 30.0, 0.0);
    let (_, _, entry) = mixed(Kind::Auto, (120.0, 120.0), &old, &new);
    assert_eq!((entry.shift_ms, entry.length_ms), (0, 5000));
}

#[test]
fn goes_back_if_something_else_follows() {
    let speaker = Speaker::new(Arc::default(), |_| {});
    set_rate(&mut speaker.shared.buffer(), RATE);
    speaker.set_ahead(100_000);
    let old = clicks(120.0, 1000.0, 20.0, 0.5);
    speaker.write(&old, RATE);
    let plan = choose(
        Transition::default(),
        &Song::default(),
        &Song::default(),
        false,
    );
    speaker.mix(plan);
    let new = clicks(120.0, 3000.0, 30.0, 0.0);
    new.chunks(2048)
        .for_each(|part| _ = speaker.write(part, RATE));
    assert!(matches!(speaker.begins(), Begins::In(1.., _)));
    assert!(speaker.leave_mix());
    let samples: Vec<f32> = speaker.shared.buffer().samples.iter().copied().collect();
    assert!(samples == old);
    assert_eq!(speaker.shared.buffer().starts, 0);
}

/// Without a device, but in real time.
#[test]
fn has_no_gap() {
    let speaker = Speaker::new(Arc::default(), |_| {});
    let plan = choose(
        Transition::default(),
        &Song::default(),
        &Song::default(),
        true,
    );
    speaker.set_ahead(plan.ahead_ms());
    speaker.open();
    let sound = |range: std::ops::Range<usize>| -> Vec<f32> {
        range
            .flat_map(|n| [(n as f32 * 0.05).sin() * 0.5; 2])
            .collect()
    };
    let half = RATE as usize * 2;
    let write = |sound: Vec<f32>| {
        for part in sound.chunks(2048) {
            assert!(speaker.write(part, RATE));
        }
    };
    write(sound(0..half));
    speaker.mix(plan);
    write(sound(half..half * 3 / 2));
    std::thread::sleep(Duration::from_millis(3500));
    let heard = speaker.heard();
    let wanted = sound(0..half * 3 / 2);
    let first = heard.iter().position(|s| *s != 0.0).unwrap() - 1;
    let same = heard[first..].iter().zip(wanted.iter().step_by(2));
    assert_eq!(same.filter(|(a, b)| a != b).count(), 0);
    assert!(heard.len() - first >= half * 3 / 2);
}
