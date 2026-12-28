//! What a request's body gets once its engine is known: thinking on or off, and that mode's sampling.

use control::ThinkingSwitch;
use serde::Deserialize;
use serde_json::Value;

use crate::fields::{MAX_FIELDS, Route, TopLevel, object};

/// A request's `chat_template_kwargs`, of which `check` lets through only `enable_thinking`.
#[derive(Deserialize)]
struct TemplateArguments {
    enable_thinking: Option<bool>,
}

/// A Responses API request's `reasoning`, of which only the effort turns thinking on or off.
#[derive(Deserialize)]
struct Reasoning {
    effort: String,
}

/// `body`, a JSON body as `Checked::body_for` gives it, for the engine named `engine_model` in
/// Lemonade, which a request that waited may have found after the body was built. For an engine
/// of a model whose thinking is optional, given its `switch`, a chat or Responses request also gets its card's
/// sampling in `switch`, in the fields it leaves out, for the mode its engine will use; a
/// reasoning effort that picks it also sets `enable_thinking`, as llama-server turns thinking off
/// for an effort but never on. `None` if `body` isn't one `body_for` gave.
pub fn for_engine(
    route: Route,
    body: &[u8],
    engine_model: &str,
    switch: Option<&ThinkingSwitch>,
) -> Option<Vec<u8>> {
    // `body_for` adds `store` to a Responses body that may already hold the most fields.
    let Ok(TopLevel(Ok(fields))) = serde_json::from_slice::<TopLevel<'_, { MAX_FIELDS + 1 }>>(body)
    else {
        return None;
    };
    let raw = |name: &str| {
        fields
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.get())
    };
    let mut set = vec![(
        "model",
        Some(Value::String(engine_model.to_owned()).to_string()),
    )];
    if let Some(switch) = switch {
        let effort = match route {
            Route::ChatCompletions => {
                raw("reasoning_effort").and_then(|value| serde_json::from_str::<String>(value).ok())
            }
            Route::Responses => raw("reasoning")
                .and_then(|value| serde_json::from_str::<Reasoning>(value).ok())
                .map(|reasoning| reasoning.effort),
            _ => None,
        };
        // Lemonade drops a Messages request's chat template arguments, so they pick no mode there.
        let asked = raw("chat_template_kwargs")
            .filter(|_| route != Route::Messages)
            .and_then(|value| serde_json::from_str::<TemplateArguments>(value).ok())
            .and_then(|kwargs| kwargs.enable_thinking);
        // Lemonade v2026.50.10 turns a chat request's thinking off for its own enable_thinking,
        // else thinking, of false (thinking_controls.cpp), and llama-server for an effort of
        // none or off, over the template switch (server-common.cpp).
        let flag =
            |name: &str| raw(name).and_then(|value| serde_json::from_str::<Value>(value).ok());
        let lemonade_off = route == Route::ChatCompletions
            && match (flag("enable_thinking"), flag("thinking")) {
                (Some(Value::Bool(on)), _) | (None, Some(Value::Bool(on))) => !on,
                (None, Some(Value::Object(thinking))) => {
                    thinking.get("type").and_then(Value::as_str) == Some("disabled")
                }
                _ => false,
            };
        let effort_off = effort
            .as_deref()
            .is_some_and(|effort| matches!(effort, "none" | "off"));
        let from_effort =
            effort.map(|effort| !matches!(effort.as_str(), "none" | "minimal" | "off"));
        let on = if lemonade_off || effort_off {
            Some(false)
        } else {
            asked.or(from_effort)
        };
        if let Some(on) = on {
            if asked.is_none() {
                set.push((
                    "chat_template_kwargs",
                    Some(format!(r#"{{"enable_thinking":{on}}}"#)),
                ));
            }
            let sampling = if on { &switch.on } else { &switch.off };
            set.extend(
                sampling
                    .iter()
                    .filter(|(field, _)| raw(field).is_none())
                    .map(|(field, value)| (field.as_str(), Some(value.to_string()))),
            );
        }
    }
    Some(object(&fields, &set).into_bytes())
}

#[cfg(test)]
mod tests;
