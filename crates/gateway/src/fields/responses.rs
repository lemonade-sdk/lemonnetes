//! The Responses API's request shapes: input items and tools, and nothing that reaches a stored
//! response.

use std::fmt;

use http::StatusCode;
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde_json::value::RawValue;

use crate::fields::chat::{ChatToolCall, chat_tool_names, inline, not_inline, within_chat_shapes};
use crate::fields::{All, Entry, Shaped, top_level};
use crate::refusal::Refusal;

/// Responses API fields that reach a stored response or conversation.
pub(crate) const STATEFUL_FIELDS: [&str; 2] = ["previous_response_id", "conversation"];

/// Responses API input items that carry their content inline. An item without a type is a
/// message only if it has a role; otherwise, like `item_reference`, it names a stored item.
const INPUT_ITEM_TYPES: [&str; 4] = [
    "message",
    "function_call",
    "function_call_output",
    "reasoning",
];

/// What a Responses API input item says about itself, and its tool calls: llama-server keeps a
/// message item's other fields in the chat message it makes of it.
#[derive(Deserialize)]
struct InputItem<'a> {
    #[serde(rename = "type")]
    kind: Option<String>,
    role: Option<IgnoredAny>,
    #[serde(borrow)]
    tool_calls: Option<&'a RawValue>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    #[serde(borrow)]
    output: Option<&'a RawValue>,
}

/// A Responses API content part, as far as its image goes: llama-server makes an `input_image`'s
/// `image_url` the URL of a chat part's image.
#[derive(Deserialize)]
struct ResponsesImage<'a> {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(borrow)]
    image_url: Option<&'a RawValue>,
}

impl Shaped for ResponsesImage<'_> {
    fn shaped(&self) -> bool {
        self.kind.as_deref() != Some("input_image")
            || self
                .image_url
                .and_then(|url| serde_json::from_str::<String>(url.get()).ok())
                .is_none_or(|url| inline(&url))
    }
}

/// The first input item that names stored state, a type that isn't served, or tool calls of a
/// shape llama-server would log whole, if any; items are read one at a time and dropped.
pub(crate) struct InputItems(pub(crate) Option<Refusal>);

impl<'de> Deserialize<'de> for InputItems {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Items;
        impl<'de> Visitor<'de> for Items {
            type Value = InputItems;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list of input items")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self::Value, A::Error> {
                let mut refused = None;
                while let Some(item) = items.next_element::<InputItem<'de>>()? {
                    let calls_shaped = item.tool_calls.is_none_or(|calls| {
                        serde_json::from_str::<All<ChatToolCall>>(calls.get())
                            .is_ok_and(|all| all.0)
                    });
                    let media_inline = [item.content, item.output].iter().flatten().all(|parts| {
                        !parts.get().starts_with('[')
                            || serde_json::from_str::<All<Entry<ResponsesImage>>>(parts.get())
                                .is_ok_and(|all| all.0)
                    });
                    let problem = match (item.kind.as_deref(), item.role.is_some()) {
                        _ if !media_inline => Some(not_inline()),
                        _ if !calls_shaped => Some(Refusal::new(
                            StatusCode::BAD_REQUEST,
                            "invalid_body",
                            "an input item's tool_calls are an array of tool calls of type function with a named function, as llama-server reads them",
                        )),
                        (Some(kind), _) if INPUT_ITEM_TYPES.contains(&kind) => None,
                        (None, true) => None,
                        (Some("item_reference") | None, _) => Some(Refusal::new(
                            StatusCode::BAD_REQUEST,
                            "stored_state",
                            "an input item without its content names a stored item, which this server doesn't keep",
                        )),
                        (Some(kind), _) => Some(Refusal::new(
                            StatusCode::BAD_REQUEST,
                            "unsupported_input",
                            format!("input items of type {kind} aren't served"),
                        )),
                    };
                    refused = refused.or(problem);
                }
                Ok(InputItems(refused))
            }
        }
        deserializer.deserialize_seq(Items)
    }
}

/// A Responses API tool, which llama-server makes the function of a chat tool if its type is
/// function: then a name that isn't text, or a description or `defer_loading` of another shape,
/// logs every tool of the request, as a chat tool's would. A tool of another type it skips, logging
/// the type as the request gave it.
#[derive(Deserialize)]
struct ResponsesTool<'a>(#[serde(borrow)] &'a RawValue);

impl Shaped for ResponsesTool<'_> {
    fn shaped(&self) -> bool {
        let Ok(tool) = top_level(self.0.get().as_bytes()) else {
            return false;
        };
        let field = |name: &str| tool.iter().find(|(k, _)| k == name).map(|(_, v)| v.get());
        let function = field("type")
            .and_then(|kind| serde_json::from_str::<String>(kind).ok())
            .is_some_and(|kind| kind == "function");
        function
            && (field("name").is_some_and(|name| name.starts_with('"'))
                && field("description").is_none_or(|d| d.starts_with('"'))
                && field("defer_loading").is_none_or(|d| matches!(d, "true" | "false")))
    }
}

/// A Responses API tool's type and name, which name a chat tool's function if it's of type
/// function.
#[derive(Deserialize)]
struct ResponsesNamed<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<&'a RawValue>,
    #[serde(borrow)]
    name: Option<&'a RawValue>,
}

/// Refuses a Responses request whose tools, tool choice, or `extra_params` llama-server would log
/// whole as it refused the chat request it converts the request to: the tool choice goes on as it
/// came, and `extra_params`' fields replace the converted request's.
pub(crate) fn within_responses_shapes<'a>(
    fields: &[(String, &'a RawValue)],
    extra: &[(String, &'a RawValue)],
) -> Result<(), Refusal> {
    let tools_in = |fields: &[(String, &'a RawValue)]| {
        fields
            .iter()
            .find(|(k, _)| k == "tools")
            .map(|(_, v)| v.get())
    };
    // extra_params' tools replace those converted from the request's own.
    let supplied = match tools_in(extra) {
        Some(tools) => chat_tool_names(Some(tools)),
        None => tools_in(fields)
            .and_then(|tools| serde_json::from_str::<Option<Vec<ResponsesNamed>>>(tools).ok())
            .flatten()
            .unwrap_or_default()
            .into_iter()
            .filter(|tool| {
                tool.kind
                    .and_then(|kind| serde_json::from_str::<String>(kind.get()).ok())
                    .is_some_and(|kind| kind == "function")
            })
            .filter_map(|tool| serde_json::from_str::<String>(tool.name?.get()).ok())
            .collect(),
    };
    within_chat_shapes(extra, &supplied)?;
    if fields.iter().any(|(k, tools)| {
        k == "tools"
            && tools.get() != "null"
            && !serde_json::from_str::<All<ResponsesTool>>(tools.get()).is_ok_and(|all| all.0)
    }) {
        return Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "tools is an array of tools, each of type function with a name of text, its description text, and defer_loading true or false, as llama-server reads them: it serves no other type",
        ));
    }
    // The tool choice and response format go on as they came.
    let copied: Vec<(String, &RawValue)> = fields
        .iter()
        .filter(|(k, _)| matches!(k.as_str(), "tool_choice" | "response_format"))
        .cloned()
        .collect();
    within_chat_shapes(&copied, &supplied)
}

#[cfg(test)]
mod tests;
