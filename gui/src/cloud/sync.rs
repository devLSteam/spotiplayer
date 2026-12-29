//! One round of syncing: learns what other devices changed, merges that with
//! what was changed here, and stores the result. Asks only for what is new.
//!
//! What was listened to is not merged but added up. Each device has its own
//! diary, in parts of some weeks, and only writes that one. The history from
//! Spotify belongs to all of them.

use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use spotiplayer_core::cloud::{Cloud, Save};
use spotiplayer_core::{Error, Result};

use super::merge::{merge, same, Prefer};
use super::slots::usual;
use crate::diary::Diary;

const DIARY: &str = "diary/";
/// What Spotify knew before, in place of a device.
const ARCHIVE: &str = "before";
/// How often to try again if other devices store something, too.
const TRIES: usize = 4;

/// The other end.
pub trait Store {
    fn look(&self, device: &str) -> Result<HashMap<String, i64>>;
    fn fetch(&self, names: &[String]) -> Result<Vec<Save>>;
    fn keep(&self, name: &str, data: &Value, base: i64) -> Result<Option<i64>>;
}

impl Store for Cloud {
    fn look(&self, device: &str) -> Result<HashMap<String, i64>> {
        self.look(device, env!("CARGO_PKG_VERSION"))
    }

    fn fetch(&self, names: &[String]) -> Result<Vec<Save>> {
        self.fetch(names)
    }

    fn keep(&self, name: &str, data: &Value, base: i64) -> Result<Option<i64>> {
        self.keep(name, data, base)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Known {
    version: i64,
    /// What it was then. Not for diaries, which are large.
    data: Value,
    /// Says whether a part of a diary changed.
    print: u64,
}

/// What this device and the account had in common last.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Agreed {
    pub user: String,
    pub device: String,
    /// When that was.
    pub at: i64,
    pub saves: BTreeMap<String, Known>,
}

/// To take over in the app.
pub struct Change {
    pub name: String,
    pub before: Value,
    pub new: Value,
}

/// What is there and what comes out.
pub struct Round<'a, S> {
    pub store: &'a S,
    pub agreed: Agreed,
    pub mine: BTreeMap<String, Value>,
    pub diary: Diary,
    /// The parts of the diaries of other devices.
    pub others: BTreeMap<String, Diary>,
    pub changes: Vec<Change>,
}

/// The same for equal data, in whatever order it is.
fn print(value: &Value) -> u64 {
    let mut hasher = DefaultHasher::new();
    match value {
        Value::Null => 0_u8.hash(&mut hasher),
        Value::Bool(is) => is.hash(&mut hasher),
        Value::Number(number) => number.as_f64().map(f64::to_bits).hash(&mut hasher),
        Value::String(text) => text.hash(&mut hasher),
        Value::Array(values) => {
            for value in values {
                print(value).hash(&mut hasher);
            }
        }
        Value::Object(values) => {
            let all = values.iter().map(|entry| {
                let mut hasher = DefaultHasher::new();
                (entry.0, print(entry.1)).hash(&mut hasher);
                hasher.finish()
            });
            all.fold(0_u64, u64::wrapping_add).hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// The parts of a diary under their names.
fn parts(diary: &Diary, of: &str) -> Vec<(String, Value)> {
    let parts = diary.parts().into_iter();
    parts
        .filter_map(|(number, part)| {
            let value = serde_json::to_value(part).ok()?;
            Some((format!("{DIARY}{of}/{number}"), value))
        })
        .collect()
}

/// Only this one failed; the others may still work.
fn go_on(problem: &mut Option<Error>, name: &str, result: Result<()>) -> Result<()> {
    match result {
        Err(e @ Error::Other(_)) => {
            log::warn!("cannot sync {name}: {e}");
            problem.get_or_insert(e);
            Ok(())
        }
        result => result,
    }
}

impl<S: Store> Round<'_, S> {
    /// What was achieved counts, also if it ends with an error. `archive`
    /// adds to the history from Spotify and returns all of it.
    pub fn run(&mut self, archive: impl FnOnce(Diary) -> Diary) -> Result<()> {
        let versions = self.store.look(&self.agreed.device)?;
        let version = |name: &str| versions.get(name).copied().unwrap_or(0);
        self.agreed.saves.retain(|name, _| version(name) > 0);
        let own = format!("{DIARY}{}/", self.agreed.device);
        let before = format!("{DIARY}{ARCHIVE}/");
        self.others.retain(|name, _| version(name) > 0);

        let is_new =
            |name: &str| self.agreed.saves.get(name).map(|k| k.version) != Some(version(name));
        let wanted = |name: &&String| {
            let used = self.mine.contains_key(*name) || name.starts_with(DIARY);
            used && !name.starts_with(&own) && is_new(name)
        };
        let new: Vec<String> = versions.keys().filter(wanted).cloned().collect();
        let mut new: BTreeMap<String, Save> = match new.is_empty() {
            true => BTreeMap::new(),
            false => {
                let saves = self.store.fetch(&new)?.into_iter();
                saves.map(|save| (save.name.clone(), save)).collect()
            }
        };

        let mut problem = None;
        for (name, mine) in std::mem::take(&mut self.mine) {
            let theirs = new.remove(&name);
            let result = self.slot(&name, mine, theirs, version(&name));
            go_on(&mut problem, &name, result)?;
        }

        let mut heard_before = Diary::default();
        for (name, save) in new {
            let known = Known {
                version: save.version,
                print: print(&save.data),
                ..Default::default()
            };
            match serde_json::from_value::<Diary>(save.data) {
                Ok(diary) if name.starts_with(&before) => heard_before.merge(diary),
                Ok(diary) => drop(self.others.insert(name.clone(), diary)),
                Err(e) => log::warn!("cannot read {name}: {e}"),
            }
            self.agreed.saves.insert(name, known);
        }
        let all = parts(&archive(heard_before), ARCHIVE);
        let own = parts(&self.diary, &self.agreed.device);
        for (name, part) in own.into_iter().chain(all) {
            let print = print(&part);
            let known = self.agreed.saves.get(&name);
            let there = version(&name);
            if known.is_some_and(|known| known.print == print && known.version == there) {
                continue;
            }
            let result = self.store.keep(&name, &part, there).map(|stored| {
                // Otherwise it is looked at again in the next round.
                if let Some(version) = stored {
                    let known = Known {
                        version,
                        print,
                        ..Default::default()
                    };
                    self.agreed.saves.insert(name.clone(), known);
                }
            });
            go_on(&mut problem, &name, result)?;
        }
        problem.map_or(Ok(()), Err)
    }

    fn slot(
        &mut self,
        name: &str,
        mine: Value,
        mut theirs: Option<Save>,
        mut version: i64,
    ) -> Result<()> {
        let known = self.agreed.saves.get(name).cloned();
        let (base, prefer) = match &known {
            Some(known) => (known.data.clone(), Prefer::Mine),
            None => (usual(name), Prefer::Theirs),
        };
        let mut now = mine.clone();
        // A newer version of the app knows more than this one, and that this
        // one does not have it does not mean that the user removed it.
        if let (Value::Object(all), Value::Object(known), Value::Object(base)) =
            (&mut now, usual(name), &base)
        {
            if !known.is_empty() {
                let more = base.iter().filter(|(key, _)| !known.contains_key(*key));
                all.extend(more.map(|(key, value)| (key.clone(), value.clone())));
            }
        }
        for _ in 0..TRIES {
            let there = theirs.as_ref().map(|save| &save.data);
            let there = there.or(known.as_ref().map(|known| &known.data));
            let merged = match there {
                Some(there) => merge(&base, &now, there, prefer),
                None => now.clone(),
            };
            let stored = match there {
                Some(there) if same(there, &merged) => Some(version),
                _ => self.store.keep(name, &merged, version)?,
            };
            if let Some(version) = stored {
                if !same(&merged, &now) {
                    self.changes.push(Change {
                        name: name.into(),
                        before: mine,
                        new: merged.clone(),
                    });
                }
                let known = Known {
                    version,
                    data: merged,
                    print: 0,
                };
                self.agreed.saves.insert(name.into(), known);
                return Ok(());
            }
            // Another device was faster.
            theirs = self.store.fetch(&[name.to_string()])?.pop();
            version = theirs.as_ref().map_or(0, |save| save.version);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use serde_json::json;
    use spotiplayer_player::Item;

    use super::*;
    use crate::diary::Heard;

    #[derive(Default)]
    struct Server {
        saves: RefCell<BTreeMap<String, Save>>,
        /// Does something before the next save arrives.
        meanwhile: RefCell<Option<(String, Value)>>,
        writes: RefCell<usize>,
    }

    impl Server {
        fn put(&self, name: &str, data: &Value) -> i64 {
            let mut saves = self.saves.borrow_mut();
            let version = saves.get(name).map_or(0, |save| save.version) + 1;
            let (name, data) = (name.to_string(), data.clone());
            saves.insert(
                name.clone(),
                Save {
                    name,
                    version,
                    data,
                },
            );
            version
        }
    }

    impl Store for Server {
        fn look(&self, _device: &str) -> Result<HashMap<String, i64>> {
            let saves = self.saves.borrow();
            Ok(saves
                .values()
                .map(|s| (s.name.clone(), s.version))
                .collect())
        }

        fn fetch(&self, names: &[String]) -> Result<Vec<Save>> {
            let saves = self.saves.borrow();
            Ok(names.iter().filter_map(|n| saves.get(n).cloned()).collect())
        }

        fn keep(&self, name: &str, data: &Value, base: i64) -> Result<Option<i64>> {
            if let Some((name, data)) = self.meanwhile.take() {
                self.put(&name, &data);
            }
            *self.writes.borrow_mut() += 1;
            let there = self.saves.borrow().get(name).map_or(0, |save| save.version);
            Ok((there == base).then(|| self.put(name, data)))
        }
    }

    #[derive(Default)]
    struct Device {
        agreed: Agreed,
        slots: BTreeMap<String, Value>,
        diary: Diary,
        archive: Diary,
        others: BTreeMap<String, Diary>,
    }

    impl Device {
        fn new(name: &str, slot: &str, value: Value) -> Self {
            Self {
                agreed: Agreed {
                    device: name.into(),
                    ..Default::default()
                },
                slots: BTreeMap::from([(slot.into(), value)]),
                ..Default::default()
            }
        }

        fn sync(&mut self, server: &Server) {
            let mut round = Round {
                store: server,
                agreed: self.agreed.clone(),
                mine: self.slots.clone(),
                diary: self.diary.clone(),
                others: self.others.clone(),
                changes: Vec::new(),
            };
            let archive = &mut self.archive;
            round
                .run(|new| {
                    archive.merge(new);
                    archive.clone()
                })
                .unwrap();
            for change in round.changes {
                self.slots.insert(change.name, change.new);
            }
            (self.agreed, self.others) = (round.agreed, round.others);
        }

        fn hears(&mut self, day: i64) {
            let song = Item {
                uri: "song".into(),
                ..Default::default()
            };
            let heard = Heard {
                plays: 1,
                ms: 1000,
                skips: 0,
            };
            self.diary.add(day, &song, &[], heard);
        }

        fn plays(&self) -> u32 {
            let mut all = self.diary.clone();
            self.others.values().for_each(|other| all.add_all(other));
            all.merge(self.archive.clone());
            all.days
                .values()
                .flat_map(|day| day.values())
                .map(|h| h.plays)
                .sum()
        }
    }

    #[test]
    fn two_devices_become_the_same() {
        let server = Server::default();
        let mut phone = Device::new("phone", "tempo", json!({"known": {"a": 1, "b": 1}}));
        let mut computer = Device::new("pc", "tempo", json!({"known": {"c": 1}}));
        phone.sync(&server);
        computer.sync(&server);
        phone.sync(&server);
        let all = json!({"known": {"a": 1, "b": 1, "c": 1}});
        assert_eq!(
            (&phone.slots["tempo"], &computer.slots["tempo"]),
            (&all, &all)
        );

        // Removed on one of them, added on the other one.
        phone
            .slots
            .insert("tempo".into(), json!({"known": {"b": 1, "c": 1}}));
        computer.slots.insert(
            "tempo".into(),
            json!({"known": {"a": 1, "b": 1, "c": 1, "d": 1}}),
        );
        phone.sync(&server);
        computer.sync(&server);
        phone.sync(&server);
        let all = json!({"known": {"b": 1, "c": 1, "d": 1}});
        assert_eq!(
            (&phone.slots["tempo"], &computer.slots["tempo"]),
            (&all, &all)
        );

        // Nothing is sent if nothing changed.
        let writes = *server.writes.borrow();
        phone.sync(&server);
        computer.sync(&server);
        assert_eq!(*server.writes.borrow(), writes);
    }

    #[test]
    fn nothing_is_lost_if_another_device_is_faster() {
        let server = Server::default();
        let mut phone = Device::new("phone", "blocked", json!({"a": 1}));
        phone.sync(&server);
        phone
            .slots
            .insert("blocked".into(), json!({"a": 1, "mine": 1}));
        let theirs = ("blocked".to_string(), json!({"a": 1, "theirs": 1}));
        server.meanwhile.replace(Some(theirs));
        phone.sync(&server);
        let both = json!({"a": 1, "mine": 1, "theirs": 1});
        assert_eq!(phone.slots["blocked"], both);
        assert_eq!(server.saves.borrow()["blocked"].data, both);
    }

    #[test]
    fn older_versions_keep_what_they_do_not_know() {
        let server = Server::default();
        let mut old = Device::new("old", "settings", usual("settings"));
        old.sync(&server);
        let mut new = server.saves.borrow()["settings"].data.clone();
        new["from_the_future"] = json!(7);
        server.put("settings", &new);
        old.sync(&server);
        // It reads only what it knows.
        let mut mine = usual("settings");
        mine["crossfade"] = json!(9);
        old.slots.insert("settings".into(), mine);
        old.sync(&server);
        let there = &server.saves.borrow()["settings"].data;
        assert_eq!(
            (&there["from_the_future"], &there["crossfade"]),
            (&json!(7), &json!(9))
        );
    }

    #[test]
    fn listening_adds_up() {
        let server = Server::default();
        let mut phone = Device::new("phone", "tempo", json!({}));
        let mut computer = Device::new("pc", "tempo", json!({}));
        phone.hears(20_000);
        phone.hears(20_400);
        computer.hears(20_400);
        computer.hears(20_400);
        // Both have this from the same backup.
        computer.hears(20_000);
        phone.archive = phone.diary.clone();
        for _ in 0..2 {
            phone.sync(&server);
            computer.sync(&server);
        }
        assert_eq!((phone.plays(), computer.plays()), (4, 4));
        assert_eq!(computer.archive, phone.archive);

        computer.hears(20_401);
        let writes = *server.writes.borrow();
        computer.sync(&server);
        phone.sync(&server);
        assert_eq!(phone.plays(), 5);
        // Only the last weeks are sent again.
        assert_eq!(*server.writes.borrow(), writes + 1);
    }
}
