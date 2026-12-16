//! A JSON body's field rules, from its first byte's route: a body the gateway passes goes to the
//! engine as a JSON object naming the engine's model, which passes again, and takes a model card's
//! sampling.

#![no_main]

use control::ThinkingSwitch;
use gateway::fields::{self, Route};
use libfuzzer_sys::fuzz_target;
use serde::Deserialize;
use serde_json::value::RawValue;

/// The engine's body, its fields raw JSON as the gateway keeps them, so a number past f64's range
/// in one is no failure.
#[derive(Deserialize)]
struct Sent<'a> {
    model: String,
    #[serde(borrow)]
    store: Option<&'a RawValue>,
}

fuzz_target!(|data: &[u8]| {
    let Some((&pick, body)) = data.split_first() else {
        return;
    };
    let route = Route::ALL[usize::from(pick) % Route::ALL.len()];
    let Ok(checked) = fields::check(route, body) else {
        return;
    };
    assert!(!checked.model.is_empty());
    let sent = checked.body_for("user.engine");
    let parsed: Sent = serde_json::from_slice(&sent).expect("the engine's body is a JSON object");
    assert_eq!(parsed.model, "user.engine");
    if route == Route::Responses {
        assert_eq!(parsed.store.map(RawValue::get), Some("false"));
    }
    let sampling = |temperature: f64| {
        let mut fields = serde_json::Map::new();
        fields.insert("temperature".to_owned(), temperature.into());
        fields
    };
    let switch = ThinkingSwitch {
        off: sampling(0.7),
        on: sampling(1.0),
    };
    let switched = fields::for_engine(route, &sent, "user.engine", Some(&switch))
        .expect("the engine's body takes a card's sampling");
    let switched: Sent =
        serde_json::from_slice(&switched).expect("the switched body is a JSON object");
    assert_eq!(switched.model, "user.engine");
    // The Responses API's added store field can take a body past its field limit.
    match fields::check(route, &sent) {
        Ok(again) => assert_eq!(again.model, "user.engine"),
        Err(refusal) => assert!(
            route == Route::Responses && refusal.code == "too_many_fields",
            "the engine's body is refused: {}",
            refusal.code
        ),
    }
});
