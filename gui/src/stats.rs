//! A small display of how fast the app is, for phones where nothing else can
//! tell. Tapping the version in the settings five times shows it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, RenderingState, Timer, TimerMode};

use crate::{App, Look};

/// Longer waits mean that nothing moved, not that a frame was slow.
const STILL: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Frames {
    last: Option<Instant>,
    /// How long the frames since the last look took.
    took: Vec<Duration>,
}

impl Frames {
    fn drawn(&mut self, now: Instant) {
        if let Some(last) = self.last.replace(now) {
            let took = now - last;
            if took < STILL {
                self.took.push(took);
            }
        }
    }

    /// Frames per second and the longest one, if anything moved.
    fn sum_up(&mut self) -> Option<(f64, Duration)> {
        let took = std::mem::take(&mut self.took);
        let total: Duration = took.iter().sum();
        // A few frames say nothing.
        (took.len() >= 5).then(|| {
            let longest = took.iter().max().copied().unwrap_or_default();
            (took.len() as f64 / total.as_secs_f64(), longest)
        })
    }
}

pub fn connect(app: &App, started: Instant) {
    let frames = Rc::new(RefCell::new(Frames::default()));
    let first = Rc::new(Cell::new(None));
    let (seen, first_seen) = (frames.clone(), first.clone());
    let heard = app.window().set_rendering_notifier(move |state, _| {
        if matches!(state, RenderingState::AfterRendering) {
            let now = Instant::now();
            if first_seen.get().is_none() {
                first_seen.set(Some(now - started));
            }
            seen.borrow_mut().drawn(now);
        }
    });
    if let Err(e) = heard {
        log::debug!("frames are not counted: {e}");
    }
    let timer = Timer::default();
    let weak = app.as_weak();
    app.global::<Look>().on_toggle_stats(move || {
        let Some(app) = weak.upgrade() else { return };
        if timer.running() {
            timer.stop();
            app.global::<Look>().set_stats("".into());
            return;
        }
        app.global::<Look>().set_stats("…".into());
        frames.borrow_mut().took.clear();
        let (weak, frames, first) = (weak.clone(), frames.clone(), first.clone());
        let mut last = (Instant::now(), cpu_time());
        let mut speed = None;
        timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
            let Some(app) = weak.upgrade() else { return };
            speed = frames.borrow_mut().sum_up().or(speed);
            let now = (Instant::now(), cpu_time());
            let mut parts = Vec::new();
            if let Some((fps, longest)) = speed {
                parts.push(format!("{fps:.0} fps, max {} ms", longest.as_millis()));
            }
            if let Some(megabytes) = memory() {
                parts.push(format!("{megabytes} MB"));
            }
            if let (Some(before), Some(after)) = (last.1, now.1) {
                let share = (after - before).as_secs_f64() / (now.0 - last.0).as_secs_f64();
                parts.push(format!("CPU {:.0} %", share * 100.0));
            }
            if let Some(first) = first.get() {
                parts.push(format!("start {} ms", first.as_millis()));
            }
            last = now;
            app.global::<Look>().set_stats(parts.join("  ").into());
        });
    });
}

/// What the app has for itself and its part of what it shares, in megabytes.
fn memory() -> Option<u64> {
    let read = |path, name| {
        let text = std::fs::read_to_string(path).ok()?;
        kilobytes(&text, name)
    };
    read("/proc/self/smaps_rollup", "Pss:")
        .or_else(|| read("/proc/self/status", "VmRSS:"))
        .map(|kilobytes| kilobytes / 1024)
}

fn kilobytes(text: &str, name: &str) -> Option<u64> {
    let line = text.lines().find_map(|line| line.strip_prefix(name))?;
    line.split_whitespace().next()?.parse().ok()
}

fn cpu_time() -> Option<Duration> {
    ticks(&std::fs::read_to_string("/proc/self/stat").ok()?)
        // Linux and Android both count in hundredths of a second.
        .map(|ticks| Duration::from_millis(ticks * 10))
}

fn ticks(stat: &str) -> Option<u64> {
    // The name may contain anything, so count from its end.
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(11);
    let user: u64 = fields.next()?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    Some(user + system)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_moving_frames() {
        let mut frames = Frames::default();
        let start = Instant::now();
        assert!(frames.sum_up().is_none());
        for i in 0..=10 {
            frames.drawn(start + Duration::from_millis(10 * i));
        }
        frames.drawn(start + Duration::from_secs(5));
        let (fps, longest) = frames.sum_up().unwrap();
        assert_eq!(fps.round(), 100.0);
        assert_eq!(longest, Duration::from_millis(10));
        assert!(frames.sum_up().is_none());
    }

    #[test]
    fn reads_what_the_system_tells() {
        assert_eq!(
            kilobytes("Rss:  9 kB\nPss:   2048 kB\n", "Pss:"),
            Some(2048)
        );
        let stat = "12 (a) b) S 1 1 1 0 -1 4194560 1 0 0 0 250 50 0 0 20 0 9 0 7";
        assert_eq!(ticks(stat), Some(300));
    }
}
