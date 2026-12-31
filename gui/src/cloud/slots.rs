//! What is the same on all devices, in a form that can be merged: everything
//! has a name instead of a place in a list.
//!
//! Left out is what belongs to one device: downloads and their folder, the
//! volume, the space for music, the frame rate, and every sign-in.

use std::collections::BTreeMap;
use std::rc::Rc;

use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use spotiplayer_core::settings::Settings;

use super::merge::{merge, Prefer};
use crate::{account, drama, mix, tempo, wishes, App, Controller};

/// Settings that say something about the device.
const OF_DEVICE: [&str; 13] = [
    "output_dir",
    "local_dir",
    "lag_ms",
    "volume",
    "frame_rate",
    "cache_mb",
    "wifi_only",
    "welcomed",
    "without_spotify",
    "remote",
    "stays",
    "library_width",
    "debug",
];

pub const NAMES: [&str; 6] = ["settings", "blocked", "mix", "tempo", "dramas", "history"];

fn value(of: &impl Serialize) -> Value {
    serde_json::to_value(of).unwrap_or_default()
}

fn settings(of: &Settings) -> Value {
    let mut value = value(of);
    if let Some(all) = value.as_object_mut() {
        all.retain(|name, _| !OF_DEVICE.contains(&name.as_str()));
    }
    value
}

/// What there is before the user changed anything.
pub fn usual(name: &str) -> Value {
    match name {
        "settings" => settings(&Settings::default()),
        _ => json!({}),
    }
}

/// A list whose entries have an address.
fn by_uri(list: &Value) -> Value {
    let entries = list.as_array().into_iter().flatten();
    let named = entries.filter_map(|e| Some((e["uri"].as_str()?.to_string(), e.clone())));
    Value::Object(named.collect())
}

fn entries(of: &Value) -> Value {
    let entries = of.as_object().into_iter().flatten();
    Value::Array(entries.map(|(_, entry)| entry.clone()).collect())
}

/// A set of names.
fn as_names(list: &Value) -> Value {
    let names = list.as_array().into_iter().flatten();
    let names = names.filter_map(|name| Some((name.as_str()?.to_string(), Value::Bool(true))));
    Value::Object(names.collect())
}

fn from_names(names: &Value) -> Value {
    let names = names.as_object().into_iter().flatten();
    Value::Array(names.map(|(name, _)| name.clone().into()).collect())
}

fn read(c: &Controller, name: &str) -> Value {
    match name {
        "settings" => settings(&c.settings.borrow()),
        "blocked" => by_uri(&value(&wishes::kept())["blocked"]),
        "mix" => {
            let mut kept = value(&mix::kept());
            kept["lists"] = as_names(&kept["lists"]);
            kept
        }
        "tempo" => value(&tempo::kept()),
        "dramas" => {
            let mut kept = value(&drama::kept());
            // Only says what the player here has to go back to.
            kept.as_object_mut().map(|kept| kept.remove("music"));
            kept
        }
        "history" => {
            let (played, positions) = account::places();
            let played = played.into_iter().map(|(entry, at)| {
                let uri = entry.uri.clone();
                (uri, json!({"entry": value(&entry), "at": at}))
            });
            json!({"played": Value::Object(played.collect()), "positions": positions, "searches": account::searches()})
        }
        _ => json!({}),
    }
}

/// Everything as it is now.
pub fn all(c: &Controller) -> BTreeMap<String, Value> {
    let named = NAMES
        .iter()
        .map(|name| ((*name).to_string(), read(c, name)));
    named.collect()
}

fn parse<T: DeserializeOwned>(name: &str, value: Value) -> Option<T> {
    match serde_json::from_value(value) {
        Ok(read) => Some(read),
        Err(e) => {
            // Maybe from a newer version. Then it stays as it is here.
            log::warn!("cannot use the {name} of the account: {e}");
            None
        }
    }
}

/// Takes over what came from the account. `before` is what was here when it
/// was asked, as more may have changed meanwhile. `false` if it cannot be read.
pub fn apply(c: &Rc<Controller>, app: &App, name: &str, before: &Value, new: &Value) -> bool {
    let mut new = merge(before, &read(c, name), new, Prefer::Mine);
    match name {
        "settings" => {
            let mut all = value(&*c.settings.borrow());
            if let (Some(all), Value::Object(new)) = (all.as_object_mut(), new) {
                all.extend(
                    new.into_iter()
                        .filter(|(n, _)| !OF_DEVICE.contains(&n.as_str())),
                );
            }
            let settings = parse::<Settings>(name, all);
            settings.map(|settings| c.change_settings(|now| *now = settings))
        }
        "blocked" => {
            let kept = parse(name, json!({"blocked": entries(&new)}));
            kept.map(|kept| wishes::replace(app, kept))
        }
        "mix" => {
            new["lists"] = from_names(&new["lists"]);
            parse(name, new).map(|kept| mix::replace(app, kept))
        }
        "tempo" => parse(name, new).map(tempo::replace),
        "dramas" => parse(name, new).map(|kept| drama::replace(app, kept)),
        "history" => {
            let played = new["played"].as_object().cloned().unwrap_or_default();
            let entry = |played: Value| {
                let Value::Object(mut played) = played else {
                    return None;
                };
                let at = played.get("at")?.as_i64()?;
                Some((parse(name, played.remove("entry")?)?, at))
            };
            let played = played.into_iter().filter_map(|(_, played)| entry(played));
            let positions = parse(name, new["positions"].take()).unwrap_or_default();
            let searches = parse(name, new["searches"].take()).unwrap_or_default();
            account::replace_heard(played.collect(), positions, searches);
            crate::pages::library_changed(app);
            Some(())
        }
        _ => None,
    }
    .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_about_the_device_leaves_it() {
        let mine = Settings {
            output_dir: Some("/home/ada/Music".into()),
            local_dir: Some("/home/ada/Files".into()),
            accent: "#4c9dff".into(),
            ..Default::default()
        };
        let sent = settings(&mine);
        assert_eq!(sent["accent"], "#4c9dff");
        assert!(!sent.to_string().contains("ada"));
        let left = OF_DEVICE.iter().filter(|name| sent.get(name).is_some());
        assert_eq!(left.count(), 0);
        // All of them are real settings.
        let all = value(&mine);
        assert!(OF_DEVICE.iter().all(|name| all.get(name).is_some()));
    }

    #[test]
    fn lists_come_back_as_they_were() {
        let list = json!([{"uri": "a", "name": "A"}, {"uri": "b", "name": "B"}]);
        assert_eq!(entries(&by_uri(&list)), list);
        let names = json!(["x", "y"]);
        assert_eq!(from_names(&as_names(&names)), names);
    }
}
