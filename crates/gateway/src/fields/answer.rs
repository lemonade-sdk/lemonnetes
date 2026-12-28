//! An engine's answer as its client gets it: naming the model the client asked for, and nothing of
//! the prompt cache.

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::fields::{object, top_level};

/// An answer's fields that say how much of its prompt the engine's cache served or how long its
/// parts took: llama-server's `timings`, which holds `cache_n`, and the `prompt_progress` it sends
/// with `return_progress`, which holds `cache`.
const CACHE_FIELDS: [&str; 2] = ["timings", "prompt_progress"];

/// The fields of an answer's `usage` that count its prompt's cached tokens: chat completions'
/// `prompt_tokens_details`, the Responses API's `input_tokens_details`, and the Messages API's
/// cache counts.
const CACHE_USAGE: [&str; 4] = [
    "prompt_tokens_details",
    "input_tokens_details",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
];

/// What a streamed event says of the output it carries, in the shapes of chat completions, the
/// Responses API, and the Messages API; every other field is skipped unread.
#[derive(Deserialize)]
struct Generated {
    #[serde(rename = "type")]
    kind: Option<String>,
    choices: Option<Vec<Choice>>,
    item: Option<Item>,
    content_block: Option<Item>,
    delta: Option<Piece>,
}

/// A Responses API delta's text, or a Messages API content block delta's text, thinking, or
/// tool input.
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

/// An answer, or one streamed event's data, as its client gets it: each `model` it names set to
/// `model`, and without what says how much of its prompt the engine's cache served, or how long
/// the prompt took, which would let one key test whether another at its label sent a prompt. Both
/// hold for the answer, and for the `message` or `response` it carries, as Messages and Responses
/// streams do. `None` if it has neither, so it goes on as it came; `Unreadable` if it, or a
/// `usage`, `message`, or `response` object in it, isn't an object the gateway reads, so nothing
/// could be dropped from it.
pub fn for_client(answer: &[u8], model: &str) -> Result<Option<String>, Unreadable> {
    let fields = top_level(answer).map_err(|_| Unreadable)?;
    rebuilt(&fields, &Value::String(model.to_owned()).to_string(), true)
}

/// An engine's answer, or event, that the gateway can't read to give its client.
#[derive(Debug, PartialEq, Eq)]
pub struct Unreadable;

/// `fields` as `for_client` gives them, naming the model `name`, and so for the `message` or
/// `response` they carry if `carrying`; `None` if that changes nothing.
fn rebuilt<'a>(
    fields: &[(String, &'a RawValue)],
    name: &str,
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
                    && let Some(given) = rebuilt(&carried, name, false)?
                {
                    set.push((key.as_str(), Some(given)));
                }
            }
            field if CACHE_FIELDS.contains(&field) => set.push((field, None)),
            _ => {}
        }
    }
    Ok((!set.is_empty()).then(|| object(fields, &set)))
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
            Some(
                input
                    .saturating_add(read)
                    .saturating_add(created)
                    .to_string(),
            ),
        ));
    }
    object(usage, &set)
}

/// Whether a streamed event's data carries generated output, not a role, a lifecycle event, or a
/// ping: a chat completion chunk with content, reasoning, or tool calls; a Responses API text,
/// reasoning, or function call's arguments delta, or a function call added; or a Messages API
/// content block delta, each with some text, or a tool use's block started, which names the tool.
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
                || delta
                    .reasoning_content
                    .as_ref()
                    .is_some_and(|text| !text.is_empty())
                || delta
                    .tool_calls
                    .as_ref()
                    .is_some_and(|calls| !calls.is_empty())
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

/// The kind of error one streamed event's data reports, if it reports one: its `error`'s `type`, as
/// chat completions and the Messages API give it, or the `code` of the Responses API's `error`
/// event or of its failed response; `unknown` for an error that names neither.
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
