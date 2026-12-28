//! What the user pinned, and what is not to count for their taste. Kept in a
//! file, so it is there at once, and in their account. UI thread only.

use std::cell::RefCell;
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::{account, pages, App, Controller};

const FILE: &str = "marks.json";
/// Spotify may still give the old state so long after a change.
const SETTLED: i64 = 30 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mark {
    Pinned,
    /// Does not count for the taste.
    Ignored,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Change {
    mark: Mark,
    uri: String,
    on: bool,
    time: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Marks {
    /// The latest first.
    pinned: Vec<String>,
    ignored: Vec<String>,
    changes: Vec<Change>,
}

impl Marks {
    fn all(&mut self, mark: Mark) -> &mut Vec<String> {
        match mark {
            Mark::Pinned => &mut self.pinned,
            Mark::Ignored => &mut self.ignored,
        }
    }

    fn put(&mut self, mark: Mark, uri: &str, on: bool) {
        let all = self.all(mark);
        all.retain(|known| known != uri);
        if on {
            all.insert(0, uri.into());
        }
    }

    fn set(&mut self, mark: Mark, uri: &str, on: bool, time: i64) {
        self.put(mark, uri, on);
        self.changes.retain(|c| c.mark != mark || c.uri != uri);
        let uri = uri.into();
        self.changes.push(Change {
            mark,
            uri,
            on,
            time,
        });
    }

    /// Takes over what Spotify knows, except for the latest changes.
    fn take(&mut self, mark: Mark, all: Vec<String>, time: i64) {
        *self.all(mark) = all;
        self.changes.retain(|change| time - change.time < SETTLED);
        for change in self.changes.clone() {
            let known = self.all(mark).contains(&change.uri);
            if change.mark == mark && known != change.on {
                self.put(mark, &change.uri, change.on);
            }
        }
    }
}

thread_local! {
    static MARKS: RefCell<Marks> = RefCell::new(account::load(FILE));
}

fn change<T>(change: impl FnOnce(&mut Marks) -> T) -> T {
    MARKS.with_borrow_mut(|marks| {
        let value = change(marks);
        account::save(FILE, marks);
        value
    })
}

pub fn pinned() -> Vec<String> {
    MARKS.with_borrow(|marks| marks.pinned.clone())
}

pub fn is(mark: Mark, uri: &str) -> bool {
    MARKS.with_borrow(|marks| {
        let all = match mark {
            Mark::Pinned => &marks.pinned,
            Mark::Ignored => &marks.ignored,
        };
        all.iter().any(|known| known == uri)
    })
}

/// Shows the change at once and takes it back if Spotify refuses.
pub fn set(c: &Rc<Controller>, app: &App, mark: Mark, uri: &str, on: bool) {
    change(|marks| marks.set(mark, uri, on, account::now()));
    pages::library_changed(app);
    app.set_notice(
        match (mark, on) {
            (Mark::Pinned, true) => "Pinned to Your Library",
            (Mark::Pinned, false) => "Not pinned any more",
            (Mark::Ignored, true) => "Does not count for your taste any more",
            (Mark::Ignored, false) => "Counts for your taste again",
        }
        .into(),
    );
    let (asked, uri) = (uri.to_string(), uri.to_string());
    c.worker.ask(
        move |source| async move { source.set_mark(mark, &asked, on).await },
        move |app, answer| {
            if let Err(e) = answer {
                change(|marks| {
                    marks.put(mark, &uri, !on);
                    marks.changes.retain(|c| c.mark != mark || c.uri != uri);
                });
                app.set_notice(Default::default());
                app.set_message(e.into());
                pages::library_changed(app);
            }
        },
    );
}

/// Along with the library.
pub fn sync(c: &Controller) {
    for mark in [Mark::Pinned, Mark::Ignored] {
        c.worker.ask(
            move |source| async move { source.marks(mark).await },
            move |app, answer| {
                if let Ok(all) = answer {
                    change(|marks| marks.take(mark, all, account::now()));
                    pages::library_changed(app);
                }
            },
        );
    }
}

/// After signing out.
pub fn forget() {
    change(|marks| *marks = Marks::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_latest_changes() {
        let mut marks = Marks::default();
        marks.set(Mark::Pinned, "a", true, 100);
        marks.set(Mark::Pinned, "b", false, 100);
        marks.set(Mark::Ignored, "c", true, 100);
        // Spotify does not know them yet.
        marks.take(Mark::Pinned, vec!["b".into(), "d".into()], 200);
        assert_eq!(marks.pinned, ["a", "d"]);
        assert_eq!(marks.ignored, ["c"]);
        // Later, it knows better.
        marks.take(Mark::Pinned, vec!["d".into()], 100 + SETTLED);
        assert_eq!(marks.pinned, ["d"]);
        assert!(marks.changes.is_empty());
    }
}
