//! An engine's answer as its client gets it: naming the model the client asked for, and nothing of
//! the prompt cache.

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::fields::{Namespaced, object, top_level};

/// An answer's fields that say how much of its prompt the engine's cache served or how long its
/// parts took: llama-server's `timings`, which holds `cache_n`, the `prompt_progress` it sends
/// with `return_progress`, which holds `cache`, and Lemonade's `x_lemonade_context`, which holds
/// `cached_prompt_tokens`.
const CACHE_FIELDS: [&str; 3] = ["timings", "prompt_progress", "x_lemonade_context"];

/// The fields of an answer's `usage` that count its prompt's cached tokens.
const CACHE_USAGE: [&str; 4] = [
    "prompt_tokens_details",
    "input_tokens_details",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
];

/// How much of a request's prompt its engine's cache served, in tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromptCache {
    pub cached: u64,
    pub prompt: u64,
}

#[derive(Deserialize)]
struct Generated {
    #[serde(rename = "type")]
    kind: Option<String>,
    choices: Option<Vec<Choice>>,
    item: Option<Item>,
    content_block: Option<Item>,
    delta: Option<Piece>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Piece {
    Text(String),
    Block {
        text: Option<String>,
        thinking: Option<String>,
        partial_json: Option<String>,
    },
}

impl Piece {
    fn is_empty(&self) -> bool {
        match self {
            Piece::Text(text) => text.is_empty(),
            Piece::Block {
                text,
                thinking,
                partial_json,
            } => [text, thinking, partial_json]
                .into_iter()
                .flatten()
                .all(String::is_empty),
        }
    }
}

#[derive(Deserialize)]
struct Choice {
    delta: Option<Delta>,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
    reasoning_content: Option<String>,
    tool_calls: Option<Vec<IgnoredAny>>,
}

#[derive(Deserialize)]
struct Item {
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// Sets each `model` to `model` and drops the prompt cache's counts and timings, which would let
/// one key test whether another at its label sent a prompt; `None` if that changes nothing.
pub fn for_client(answer: &[u8], model: &str, namespaced: &Namespaced) -> Result<Option<String>, Unreadable> {
    let fields = top_level(answer).map_err(|_| Unreadable)?;
    rebuilt(&fields, &Value::String(model.to_owned()).to_string(), namespaced, true)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Unreadable;

fn rebuilt<'a>(
    fields: &[(String, &'a RawValue)],
    name: &str,
    namespaced: &Namespaced,
    carrying: bool,
) -> Result<Option<String>, Unreadable> {
    let inner = |value: &'a RawValue| {
        let text = value.get();
        if text.starts_with('{') {
            top_level(text.as_bytes()).map(Some).map_err(|_| Unreadable)
        } else {
            Ok(None)
        }
    };
    let mut set: Vec<(&str, Option<String>)> = Vec::new();
    for (key, value) in fields {
        match key.as_str() {
            "model" => set.push(("model", Some(name.to_owned()))),
            "usage" => {
                if let Some(usage) = inner(value)?
                    && usage.iter().any(|(k, _)| CACHE_USAGE.contains(&k.as_str()))
                {
                    set.push(("usage", Some(uncached(&usage))));
                }
            }
            "message" | "response" if carrying => {
                if let Some(carried) = inner(value)?
                    && let Some(given) = rebuilt(&carried, name, namespaced, false)?
                {
                    set.push((key.as_str(), Some(given)));
                }
            }
            "item" if !namespaced.is_empty() => {
                if let Some(call) = named_back(value, namespaced)? {
                    set.push(("item", Some(call)));
                }
            }
            "output" if !namespaced.is_empty() => {
                if let Ok(items) = serde_json::from_str::<Vec<&RawValue>>(value.get()) {
                    let named: Vec<Option<String>> = items
                        .iter()
                        .map(|item| named_back(item, namespaced))
                        .collect::<Result<_, _>>()?;
                    if named.iter().any(Option::is_some) {
                        let items: Vec<String> = named
                            .into_iter()
                            .zip(&items)
                            .map(|(named, item)| named.unwrap_or_else(|| item.get().to_owned()))
                            .collect();
                        set.push(("output", Some(format!("[{}]", items.join(",")))));
                    }
                }
            }
            field if CACHE_FIELDS.contains(&field) => set.push((field, None)),
            _ => {}
        }
    }
    Ok((!set.is_empty()).then(|| object(fields, &set)))
}

/// A function call of a namespace's function, named back as the client named it: its own name,
/// and its namespace.
fn named_back(item: &RawValue, namespaced: &Namespaced) -> Result<Option<String>, Unreadable> {
    if !item.get().starts_with('{') {
        return Ok(None);
    }
    // An object that doesn't read, as with a field twice, may hold a call under its flat name.
    let fields = top_level(item.get().as_bytes()).map_err(|_| Unreadable)?;
    let text = |name: &str| {
        let raw = fields.iter().find(|(k, _)| k == name)?.1;
        serde_json::from_str::<String>(raw.get()).ok()
    };
    if text("type").as_deref() != Some("function_call") {
        return Ok(None);
    }
    let Some((namespace, name)) = text("name").and_then(|flat| namespaced.of(&flat)) else {
        return Ok(None);
    };
    let text = |value: &str| Some(Value::String(value.to_owned()).to_string());
    Ok(Some(object(
        &fields,
        &[("name", text(name)), ("namespace", text(namespace))],
    )))
}

/// `usage` without its counts of cached tokens. The Messages API leaves cached tokens out of
/// `input_tokens`, so they go back in.
fn uncached(usage: &[(String, &RawValue)]) -> String {
    let count = |name: &str| {
        usage
            .iter()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| serde_json::from_str::<u64>(v.get()).ok())
    };
    let mut set: Vec<(&str, Option<String>)> = CACHE_USAGE.map(|k| (k, None)).to_vec();
    if let (Some(input), Some(read)) = (count("input_tokens"), count("cache_read_input_tokens")) {
        let created = count("cache_creation_input_tokens").unwrap_or(0);
        set.push((
            "input_tokens",
            Some(input.saturating_add(read).saturating_add(created).to_string()),
        ));
    }
    object(usage, &set)
}

/// Whether a streamed event's data carries generated output, not a role, a lifecycle event, or a
/// ping.
pub fn carries_output(event: &[u8]) -> bool {
    let Ok(event) = serde_json::from_slice::<Generated>(event) else {
        return false;
    };
    let chunk = event
        .choices
        .iter()
        .flatten()
        .filter_map(|choice| choice.delta.as_ref())
        .any(|delta| {
            delta.content.as_ref().is_some_and(|text| !text.is_empty())
                || delta.reasoning_content.as_ref().is_some_and(|text| !text.is_empty())
                || delta.tool_calls.as_ref().is_some_and(|calls| !calls.is_empty())
        });
    let item = event.item.and_then(|item| item.kind);
    let block = event.content_block.and_then(|block| block.kind);
    chunk
        || match event.kind.as_deref() {
            Some(
                "response.output_text.delta"
                | "response.reasoning_text.delta"
                | "response.function_call_arguments.delta"
                | "content_block_delta",
            ) => event.delta.is_some_and(|delta| !delta.is_empty()),
            Some("response.output_item.added") => item.as_deref() == Some("function_call"),
            Some("content_block_start") => block.as_deref() == Some("tool_use"),
            _ => false,
        }
}

/// What an answer, or a streamed event's data, says its engine's cache served: llama-server's
/// `timings`, else Lemonade's `x_lemonade_context`, else its `usage`, at the top or in a streamed
/// `response` or `message`.
pub fn prompt_cache(answer: &[u8]) -> Option<PromptCache> {
    let says = |field: &[u8]| answer.windows(field.len()).any(|w| w == field);
    if ![
        &b"\"cache_n\""[..],
        b"\"cached_prompt_tokens\"",
        b"\"cached_tokens\"",
        b"\"cache_read_input_tokens\"",
    ]
    .into_iter()
    .any(says)
    {
        return None;
    }
    let answer: Value = serde_json::from_slice(answer).ok()?;
    let count = |pointer: &str| answer.pointer(pointer).and_then(Value::as_u64);
    let counted = |cached: Option<u64>, rest: Option<u64>| {
        let cached = cached?;
        Some(PromptCache {
            cached,
            prompt: cached.saturating_add(rest?),
        })
    };
    let usage = |at: &str| {
        let field = |name: &str| count(&format!("{at}/{name}"));
        if let Some(read) = field("cache_read_input_tokens") {
            let created = field("cache_creation_input_tokens").unwrap_or(0);
            return counted(Some(read), Some(field("input_tokens")?.saturating_add(created)));
        }
        let cached =
            field("prompt_tokens_details/cached_tokens").or_else(|| field("input_tokens_details/cached_tokens"))?;
        let prompt = field("prompt_tokens").or_else(|| field("input_tokens"))?;
        counted(Some(cached), prompt.checked_sub(cached))
    };
    counted(count("/timings/cache_n"), count("/timings/prompt_n"))
        .or_else(|| {
            counted(
                count("/x_lemonade_context/cached_prompt_tokens"),
                count("/x_lemonade_context/uncached_prompt_tokens"),
            )
        })
        .or_else(|| {
            ["/usage", "/response/usage", "/message/usage"]
                .into_iter()
                .find_map(usage)
        })
}

pub fn engine_error(event: &[u8]) -> Option<String> {
    if !event.windows(7).any(|w| w == b"\"error\"") {
        return None;
    }
    let event: Value = serde_json::from_slice(event).ok()?;
    let (error, keys) = match event.get("type").and_then(Value::as_str) {
        Some("response.failed") => (event.pointer("/response/error")?, ["code", "type"]),
        Some("error") if event.get("error").is_none() => (&event, ["code", "type"]),
        _ => (event.get("error")?, ["type", "code"]),
    };
    if error.is_null() {
        return None;
    }
    Some(
        keys.iter()
            .find_map(|key| error.get(key)?.as_str())
            .unwrap_or("unknown")
            .to_owned(),
    )
}

#[cfg(test)]
mod tests;
