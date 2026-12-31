//! How fast the app is, for the debug mode.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, RenderingState};

use crate::App;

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

#[derive(Default)]
struct State {
    frames: Frames,
    started: Option<Instant>,
    /// How long it took until the first one was seen.
    first: Option<Duration>,
    /// The renderer tells itself when it is done.
    told: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn drawn() {
    STATE.with_borrow_mut(|state| {
        let now = Instant::now();
        if state.first.is_none() {
            state.first = state.started.map(|started| now - started);
        }
        state.frames.drawn(now);
    });
}

/// The window begins to draw. Only needed where the renderer tells nothing.
#[cfg(not(target_os = "android"))]
pub fn draws() {
    if !STATE.with_borrow(|state| state.told) {
        drawn();
    }
}

pub fn connect(app: &App, started: Instant) {
    let heard = app.window().set_rendering_notifier(move |state, _| {
        if matches!(state, RenderingState::AfterRendering) {
            drawn();
        }
    });
    if let Err(e) = &heard {
        log::debug!("the renderer does not count frames: {e}");
    }
    STATE.with_borrow_mut(|state| {
        state.started = Some(started);
        state.told = heard.is_ok();
    });
}

/// How the app did since the last look.
#[derive(Clone, Debug, Default)]
pub struct Speed {
    /// Frames per second and the longest one, when something moved last.
    pub frames: Option<(f64, Duration)>,
    pub megabytes: Option<u64>,
    /// Of one core, from 0 to 1.
    pub cpu: Option<f64>,
    pub start: Option<Duration>,
}

pub struct Meter {
    at: Instant,
    cpu: Option<Duration>,
    frames: Option<(f64, Duration)>,
}

impl Meter {
    pub fn new() -> Self {
        STATE.with_borrow_mut(|state| state.frames.took.clear());
        Self {
            at: Instant::now(),
            cpu: cpu_time(),
            frames: None,
        }
    }

    pub fn read(&mut self) -> Speed {
        let (frames, start) = STATE.with_borrow_mut(|state| (state.frames.sum_up(), state.first));
        self.frames = frames.or(self.frames);
        let (at, cpu) = (Instant::now(), cpu_time());
        let used = cpu.zip(self.cpu).map(|(now, before)| now - before);
        let share = used.map(|used| used.as_secs_f64() / (at - self.at).as_secs_f64().max(0.001));
        (self.at, self.cpu) = (at, cpu);
        Speed {
            frames: self.frames,
            megabytes: memory(),
            cpu: share,
            start,
        }
    }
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
