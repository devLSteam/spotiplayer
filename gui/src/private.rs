//! Listening in private: nothing of it gets into the history, the statistics
//! or what others see. Ends by itself, as in Spotify's own apps.

use std::sync::atomic::{AtomicI64, Ordering};

use crate::account::now;
use crate::{App, Client};
use slint::ComponentHandle;

const LASTS: i64 = 6 * 60 * 60;

/// When it began, or 0.
static SINCE: AtomicI64 = AtomicI64::new(0);

fn lasts(since: i64, now: i64) -> bool {
    since > 0 && now - since < LASTS
}

pub fn active() -> bool {
    lasts(SINCE.load(Ordering::Relaxed), now())
}

/// Shows whether it is still on.
pub fn show(app: &App) {
    app.global::<Client>().set_private(active());
}

pub fn toggle(app: &App) {
    let on = !active();
    SINCE.store(if on { now() } else { 0 }, Ordering::Relaxed);
    show(app);
    crate::connect::tell_again();
    app.set_notice(match on {
        true => "You listen in private for the next 6 hours".into(),
        false => "You do not listen in private any more".into(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ends_by_itself() {
        assert!(!lasts(0, 100));
        assert!(lasts(100, 100 + LASTS - 1));
        assert!(!lasts(100, 100 + LASTS));
    }
}
