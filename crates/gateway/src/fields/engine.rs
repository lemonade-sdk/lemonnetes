//! What a request's body gets once its engine is known: thinking on or off, and that mode's sampling.

use std::fmt;

use control::ThinkingSwitch;
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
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

/// What a chat request's `enable_thinking` or `thinking` says: a switch, an object whose `type`
/// may be `disabled`, or anything else, read without building the rest of its value.
enum Flag {
    Switch(bool),
    Object { disabled: bool },
    Other,
}

impl<'de> Deserialize<'de> for Flag {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Read { top: true })
    }
}

/// Reads a `Flag`, or below its top level, whether a value is the string `disabled`.
struct Read {
    top: bool,
}

impl Read {
    fn other(&self) -> Flag {
        if self.top {
            Flag::Other
        } else {
            Flag::Object { disabled: false }
        }
    }
}

impl<'de> Visitor<'de> for Read {
    type Value = Flag;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    fn visit_bool<E>(self, on: bool) -> Result<Flag, E> {
        Ok(if self.top {
            Flag::Switch(on)
        } else {
            self.other()
        })
    }

    fn visit_str<E>(self, text: &str) -> Result<Flag, E> {
        Ok(if self.top {
            Flag::Other
        } else {
            Flag::Object {
                disabled: text == "disabled",
            }
        })
    }

    fn visit_i64<E>(self, _: i64) -> Result<Flag, E> {
        Ok(self.other())
    }

    fn visit_u64<E>(self, _: u64) -> Result<Flag, E> {
        Ok(self.other())
    }

    fn visit_f64<E>(self, _: f64) -> Result<Flag, E> {
        Ok(self.other())
    }

    fn visit_unit<E>(self) -> Result<Flag, E> {
        Ok(self.other())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Flag, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(self.other())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Flag, A::Error> {
        if !self.top {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            return Ok(self.other());
        }
        let mut disabled = false;
        while let Some(key) = map.next_key::<String>()? {
            if key == "type" {
                let read = map.next_value_seed(Read { top: false })?;
                disabled = matches!(read, Flag::Object { disabled: true });
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(Flag::Object { disabled })
    }
}

impl<'de> serde::de::DeserializeSeed<'de> for Read {
    type Value = Flag;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Flag, D::Error> {
        deserializer.deserialize_any(self)
    }
}

/// A request that waited may have found its engine after `body_for` built the body. A reasoning
/// effort that picks the mode also sets `enable_thinking`, as llama-server turns thinking off for
/// an effort but never on.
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
                .filter(|value| value.starts_with('{'))
                .and_then(|value| serde_json::from_str::<Reasoning>(value).ok())
                .map(|reasoning| reasoning.effort),
            _ => None,
        };
        // Lemonade drops a Messages request's chat template arguments, so they pick no mode there.
        let asked = raw("chat_template_kwargs")
            .filter(|_| route != Route::Messages)
            .and_then(|value| serde_json::from_str::<TemplateArguments>(value).ok())
            .and_then(|kwargs| kwargs.enable_thinking);
        // Lemonade v2026.52.0 turns a chat request's thinking off for its own enable_thinking,
        // else thinking, of false (thinking_controls.cpp), and llama-server for an effort of
        // none or off, over the template switch (server-common.cpp).
        let flag =
            |name: &str| raw(name).and_then(|value| serde_json::from_str::<Flag>(value).ok());
        let lemonade_off = route == Route::ChatCompletions
            && match (flag("enable_thinking"), flag("thinking")) {
                (Some(Flag::Switch(on)), _) | (None, Some(Flag::Switch(on))) => !on,
                (None, Some(Flag::Object { disabled })) => disabled,
                _ => false,
            };
        let effort_off = effort
            .as_deref()
            .is_some_and(|effort| matches!(effort, "none" | "off"));
        let from_effort = effort.map(|effort| effort != "minimal");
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
