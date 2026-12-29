//! A Lemonade's `/api/v1/health` and `/v1/models` answers, by the first byte: each read gives only
//! names the answer holds, as serde_json reads it on its own.

#![no_main]

use gateway::preload::{loaded, registered};
use libfuzzer_sys::fuzz_target;
use serde_json::Value;

fuzz_target!(|data: &[u8]| {
    let Some((&pick, answer)) = data.split_first() else {
        return;
    };
    let read = if pick % 2 == 0 {
        loaded(answer).map(|names| names.into_iter().collect::<Vec<_>>())
    } else {
        registered(answer).map(|names| names.into_iter().collect())
    };
    let Some(names) = read else {
        return;
    };
    // serde_json skips a field it doesn't read without checking its strings' UTF-8.
    let Ok(value) = serde_json::from_slice::<Value>(answer) else {
        return;
    };
    let (list, field) = if pick % 2 == 0 {
        ("all_models_loaded", "model_name")
    } else {
        ("data", "id")
    };
    // serde reads a struct from an array too, its fields in order.
    let get = |value: &'_ Value, key: &str| -> Option<Value> {
        match value {
            Value::Array(items) => items.first().cloned(),
            _ => value.get(key).cloned(),
        }
    };
    let entries = get(&value, list).expect("the answer holds its list");
    let given: Vec<String> = entries
        .as_array()
        .expect("its list is an array")
        .iter()
        .map(|entry| {
            let name = get(entry, field).expect("each entry holds its name");
            name.as_str().expect("each name is a string").to_owned()
        })
        .collect();
    for name in &names {
        let held = given
            .iter()
            .any(|g| g == name || g.strip_prefix("user.") == Some(name.as_str()));
        assert!(held, "{name} isn't in the answer");
    }
    assert!(names.len() <= given.len());
});
