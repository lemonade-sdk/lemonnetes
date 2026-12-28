//! The Messages API's request shapes: messages and their blocks, tools, tool choice, and the system
//! role.

use std::fmt;

use http::StatusCode;
use serde::Deserialize;
use serde::de::{Deserializer, SeqAccess, Visitor};
use serde_json::value::RawValue;

use crate::fields::{All, Entry, Shaped};
use crate::refusal::Refusal;

/// What a Messages API message says about itself.
#[derive(Deserialize)]
struct Message {
    role: Option<String>,
}

/// Whether any Messages API message has the system role; messages are read one at a time and
/// dropped, and an entry that isn't a message is left for Lemonade to drop.
pub(crate) struct SystemRole(pub(crate) bool);

impl<'de> Deserialize<'de> for SystemRole {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Messages;
        impl<'de> Visitor<'de> for Messages {
            type Value = SystemRole;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list of messages")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self::Value, A::Error> {
                let mut system = false;
                while let Some(item) = items.next_element::<&'de RawValue>()? {
                    system |= serde_json::from_str::<Message>(item.get())
                        .is_ok_and(|message| message.role.as_deref() == Some("system"));
                }
                Ok(SystemRole(system))
            }
        }
        deserializer.deserialize_seq(Messages)
    }
}

/// The content block types Anthropic documents for a Messages request's messages. Lemonade logs
/// the type of a block it doesn't convert, so only these, none a request's own text, reach it.
const MESSAGES_BLOCK_TYPES: [&str; 19] = [
    "text",
    "image",
    "document",
    "search_result",
    "thinking",
    "redacted_thinking",
    "tool_use",
    "tool_result",
    "server_tool_use",
    "web_search_tool_result",
    "web_fetch_tool_result",
    "code_execution_tool_result",
    "bash_code_execution_tool_result",
    "text_editor_code_execution_tool_result",
    "tool_search_tool_result",
    "tool_reference",
    "mcp_tool_use",
    "mcp_tool_result",
    "container_upload",
];

/// The block types Anthropic documents in a tool result's content.
const TOOL_RESULT_BLOCK_TYPES: [&str; 5] = [
    "text",
    "image",
    "document",
    "search_result",
    "tool_reference",
];

/// The media types Anthropic documents for an image, which Lemonade puts in the data URL it gives
/// llama-server, which names the URL's start in its error unless it's an image's.
const IMAGE_MEDIA_TYPES: [&str; 4] = ["image/jpeg", "image/png", "image/gif", "image/webp"];

/// A Messages API message, as far as Lemonade logs what it ignores of it.
#[derive(Deserialize)]
struct AnthropicMessage<'a> {
    role: Option<String>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

impl Shaped for AnthropicMessage<'_> {
    fn shaped(&self) -> bool {
        matches!(
            self.role.as_deref(),
            None | Some("user" | "assistant" | "system")
        ) && self.content.is_none_or(|content| {
            content.get().starts_with('"')
                || serde_json::from_str::<All<Entry<AnthropicBlock>>>(content.get())
                    .is_ok_and(|all| all.0)
        })
    }
}

/// A Messages API content block, as far as Lemonade logs what it ignores of it.
#[derive(Deserialize)]
struct AnthropicBlock<'a> {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    source: Option<ImageSource>,
}

#[derive(Deserialize)]
struct ImageSource {
    media_type: Option<String>,
}

impl Shaped for AnthropicBlock<'_> {
    fn shaped(&self) -> bool {
        let Some(kind) = self.kind.as_deref() else {
            return false;
        };
        let source = self.source.as_ref().and_then(|s| s.media_type.as_deref());
        MESSAGES_BLOCK_TYPES.contains(&kind)
            && (kind != "image" || source.is_none_or(|media| IMAGE_MEDIA_TYPES.contains(&media)))
            && (kind != "tool_result"
                || self.content.is_none_or(|content| {
                    content.get().starts_with('"')
                        || serde_json::from_str::<All<Entry<ToolResultBlock>>>(content.get())
                            .is_ok_and(|all| all.0)
                }))
    }
}

/// A block of a tool result's content.
#[derive(Deserialize)]
struct ToolResultBlock {
    #[serde(rename = "type")]
    kind: Option<String>,
    source: Option<ImageSource>,
}

impl Shaped for ToolResultBlock {
    fn shaped(&self) -> bool {
        let media = self.source.as_ref().and_then(|s| s.media_type.as_deref());
        self.kind
            .as_deref()
            .is_some_and(|kind| TOOL_RESULT_BLOCK_TYPES.contains(&kind))
            && (self.kind.as_deref() != Some("image")
                || media.is_none_or(|media| IMAGE_MEDIA_TYPES.contains(&media)))
    }
}

/// A Messages API `system` block, `thinking`, or output format, by its type.
#[derive(Deserialize)]
struct Typed {
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// A Messages API `output_config`.
#[derive(Deserialize)]
struct OutputConfig {
    format: Option<Typed>,
}

/// A Messages API `tool_choice`, which Lemonade logs the type of unless it knows it, and turns into
/// a chat tool choice naming its function if it's of type tool.
#[derive(Deserialize)]
struct MessagesToolChoice {
    #[serde(rename = "type")]
    kind: Option<String>,
    name: Option<String>,
}

/// A Messages API tool, which Lemonade makes a chat tool if its name is text.
#[derive(Deserialize)]
struct MessagesTool<'a> {
    #[serde(borrow)]
    name: Option<&'a RawValue>,
}

/// Refuses a Messages request with a role, block type, image media type, or other type Lemonade
/// would log as it ignored it, or whose chat request llama-server would refuse naming the chosen
/// tool, as it does unless the request supplies that tool exactly once.
pub(crate) fn within_messages_shapes(fields: &[(String, &RawValue)]) -> Result<(), Refusal> {
    let raw = |name: &str| fields.iter().find(|(k, _)| k == name).map(|(_, v)| v.get());
    let typed = |value: &str, known: &[&str]| {
        serde_json::from_str::<Typed>(value).is_ok_and(|typed| {
            typed
                .kind
                .is_some_and(|kind| known.contains(&kind.as_str()))
        })
    };
    let shaped = raw("messages").is_none_or(|messages| {
        serde_json::from_str::<All<Entry<AnthropicMessage>>>(messages).is_ok_and(|all| all.0)
    }) && raw("system").is_none_or(|system| {
        system.starts_with('"')
            || serde_json::from_str::<Vec<&RawValue>>(system)
                .is_ok_and(|blocks| blocks.iter().all(|b| typed(b.get(), &["text"])))
    }) && raw("thinking")
        .is_none_or(|thinking| typed(thinking, &["enabled", "disabled", "adaptive"]))
        && raw("output_config").is_none_or(|config| {
            serde_json::from_str::<OutputConfig>(config).is_ok_and(|config| {
                config
                    .format
                    .is_none_or(|format| format.kind.as_deref() == Some("json_schema"))
            })
        });
    if !shaped {
        return Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            format!(
                "Lemonade takes a Messages request's roles user and assistant, its content blocks of the types Anthropic documents ({}), with tool results of {} and images of {}, its system as text or text blocks, thinking of type enabled, disabled, or adaptive, and an output_config format of type json_schema",
                MESSAGES_BLOCK_TYPES.join(", "),
                TOOL_RESULT_BLOCK_TYPES.join(", "),
                IMAGE_MEDIA_TYPES.join(", "),
            ),
        ));
    }
    let Some(choice) = raw("tool_choice") else {
        return Ok(());
    };
    let supplied: Vec<String> = raw("tools")
        .and_then(|tools| serde_json::from_str::<Vec<MessagesTool>>(tools).ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|tool| serde_json::from_str::<String>(tool.name?.get()).ok())
        .collect();
    let known = serde_json::from_str::<MessagesToolChoice>(choice).is_ok_and(|choice| match choice
        .kind
        .as_deref()
    {
        None | Some("auto" | "any" | "none") => true,
        Some("tool") => choice.name.is_some_and(|name| {
            !name.is_empty() && supplied.iter().filter(|s| **s == name).count() == 1
        }),
        Some(_) => false,
    });
    if known {
        Ok(())
    } else {
        Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "tool_choice is an object of type auto, any, none, or tool, and a tool choice of type tool names one of the request's tools, which no other tool shares the name of",
        ))
    }
}

#[cfg(test)]
mod tests;
