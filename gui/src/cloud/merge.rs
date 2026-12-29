//! Brings together what two devices changed since they last agreed. Both
//! changes count, also where something was removed.

use serde_json::{Map, Value};

/// Whom to believe if both changed the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prefer {
    Mine,
    /// For a device that is new to the account.
    Theirs,
}

/// Numbers may come back from the server written in another way.
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a == b || a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| same(a, b)))
        }
        (a, b) => a == b,
    }
}

/// When it happened, for what is only right as a whole: the place in an audio
/// drama, and when a list was played.
fn time(value: &Value) -> Option<i64> {
    let at = value.pointer("/spot/at").or_else(|| value.get("at"));
    at?.as_i64()
}

fn one(
    base: Option<&Value>,
    mine: Option<&Value>,
    theirs: Option<&Value>,
    prefer: Prefer,
) -> Option<Value> {
    let equal = |a: Option<&Value>, b: Option<&Value>| match (a, b) {
        (Some(a), Some(b)) => same(a, b),
        (a, b) => a.is_none() && b.is_none(),
    };
    if equal(mine, theirs) || equal(base, theirs) {
        return mine.cloned();
    }
    if equal(base, mine) {
        return theirs.cloned();
    }
    let (Some(mine), Some(theirs)) = (mine, theirs) else {
        // Changed here and removed there: it is still wanted.
        return mine.or(theirs).cloned();
    };
    if let (Some(here), Some(there)) = (time(mine), time(theirs)) {
        return Some(if there > here { theirs } else { mine }.clone());
    }
    if let (Value::Object(a), Value::Object(b)) = (mine, theirs) {
        let none = Map::new();
        let base = base.and_then(Value::as_object).unwrap_or(&none);
        return Some(Value::Object(objects(base, a, b, prefer)));
    }
    Some(match prefer {
        Prefer::Mine => mine.clone(),
        Prefer::Theirs => theirs.clone(),
    })
}

fn objects(
    base: &Map<String, Value>,
    mine: &Map<String, Value>,
    theirs: &Map<String, Value>,
    prefer: Prefer,
) -> Map<String, Value> {
    let new = theirs.keys().filter(|key| !mine.contains_key(*key));
    let keys = mine.keys().chain(new);
    keys.filter_map(|key| {
        let value = one(base.get(key), mine.get(key), theirs.get(key), prefer);
        Some((key.clone(), value?))
    })
    .collect()
}

/// `base` is what both had before.
pub fn merge(base: &Value, mine: &Value, theirs: &Value, prefer: Prefer) -> Value {
    one(Some(base), Some(mine), Some(theirs), prefer).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn takes_the_changes_of_both() {
        let base = json!({"theme": "green", "crossfade": 3, "studio": {"tempo": 1.0, "echo": 0}});
        let mine = json!({"theme": "blue", "crossfade": 3, "studio": {"tempo": 1.0, "echo": 5}});
        let theirs = json!({"theme": "green", "crossfade": 6, "studio": {"tempo": 0.8, "echo": 0}});
        let both = json!({"theme": "blue", "crossfade": 6, "studio": {"tempo": 0.8, "echo": 5}});
        assert_eq!(merge(&base, &mine, &theirs, Prefer::Mine), both);
        assert_eq!(merge(&base, &theirs, &mine, Prefer::Mine), both);
    }

    #[test]
    fn what_was_removed_does_not_come_back() {
        let base = json!({"a": 1, "b": 1, "c": 1});
        let mine = json!({"b": 1, "c": 2, "d": 1});
        let theirs = json!({"a": 1, "e": 1});
        let merged = merge(&base, &mine, &theirs, Prefer::Mine);
        // Only what was changed here stays, although it was removed there.
        assert_eq!(merged, json!({"c": 2, "d": 1, "e": 1}));
    }

    #[test]
    fn the_later_place_in_a_story_wins_as_a_whole() {
        let place = |part, at| json!({"x": {"spot": {"part": part, "at": at}, "over": part == 9}});
        let (base, old, new) = (place(1, 10), place(9, 20), place(2, 30));
        for (mine, theirs) in [(&old, &new), (&new, &old)] {
            assert_eq!(merge(&base, mine, theirs, Prefer::Theirs), new);
        }
    }

    #[test]
    fn a_new_device_takes_over_the_account() {
        let usual = json!({"theme": "green", "crossfade": 0});
        let mine = json!({"theme": "red", "crossfade": 9});
        let theirs = json!({"theme": "blue", "crossfade": 0});
        let merged = merge(&usual, &mine, &theirs, Prefer::Theirs);
        assert_eq!(merged, json!({"theme": "blue", "crossfade": 9}));
        assert!(same(&json!({"a": [1.0]}), &json!({"a": [1]})));
    }
}
