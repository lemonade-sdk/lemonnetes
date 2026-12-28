//! Chat completions' request shapes: messages and their media, tools, tool choice, and response
//! format.

use std::collections::HashMap;

use http::StatusCode;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::value::RawValue;

use crate::fields::{All, Entry, Shaped, top_level};
use crate::refusal::Refusal;

/// The most alternatives per token a request may ask for: `OpenAI`'s maximum `top_logprobs`, since
/// each alternative costs the engine memory until the answer ends.
const MAX_TOP_LOGPROBS: i64 = 20;

/// Fields that make one request several: each must be 1, since a request takes one slot.
const ONE_ANSWER_FIELDS: [&str; 3] = ["n", "n_cmpl", "best_of"];

/// A chat message, as far as llama-server checks one: on a message that isn't an object, a missing
/// role, content that's neither text, an array, nor null, a content part without a type, or a tool
/// call without type function and a function with a name, it logs the whole message
/// (common/chat.cpp's `common_chat_msgs_parse_oaicompat`), and Lemonade logs its error again.
#[derive(Deserialize)]
struct ChatMessage<'a> {
    #[serde(borrow)]
    role: Option<&'a RawValue>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    tool_calls: Option<All<ChatToolCall>>,
}

impl Shaped for ChatMessage<'_> {
    fn shaped(&self) -> bool {
        let parts_typed = self.content.map(RawValue::get).is_none_or(|content| {
            !content.starts_with('[')
                || serde_json::from_str::<All<ContentPart>>(content).is_ok_and(|parts| parts.0)
        });
        self.role.is_some_and(|role| role.get().starts_with('"'))
            && self
                .content
                .is_none_or(|c| c.get().starts_with(['"', '[']) || c.get() == "null")
            && parts_typed
            && self.tool_calls.as_ref().is_none_or(|calls| calls.0)
    }
}

#[derive(Deserialize)]
struct ContentPart<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<&'a RawValue>,
}

impl Shaped for ContentPart<'_> {
    fn shaped(&self) -> bool {
        self.kind.is_some()
    }
}

#[derive(Deserialize)]
pub(crate) struct ChatToolCall {
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<ChatFunction>,
}

#[derive(Deserialize)]
struct ChatFunction {
    name: Option<IgnoredAny>,
}

impl Shaped for ChatToolCall {
    fn shaped(&self) -> bool {
        self.kind.as_deref() == Some("function")
            && self.function.as_ref().is_some_and(|f| f.name.is_some())
    }
}

/// A chat request's tool, as far as llama-server checks one: on any field of another shape, a null
/// among them, it logs every tool of the request (`common_chat_tools_parse_oaicompat`).
#[derive(Deserialize)]
struct ChatTool<'a>(#[serde(borrow)] &'a RawValue);

impl Shaped for ChatTool<'_> {
    fn shaped(&self) -> bool {
        let Ok(tool) = top_level(self.0.get().as_bytes()) else {
            return false;
        };
        let Some(function) = tool
            .iter()
            .find(|(k, _)| k == "function")
            .and_then(|(_, f)| top_level(f.get().as_bytes()).ok())
        else {
            return false;
        };
        let switch = |fields: &[(String, &RawValue)], name: &str| {
            fields
                .iter()
                .find(|(k, _)| k == name)
                .is_none_or(|(_, v)| matches!(v.get(), "true" | "false"))
        };
        tool.iter()
            .any(|(k, v)| k == "type" && v.get() == r#""function""#)
            && switch(&tool, "defer_loading")
            && switch(&function, "defer_loading")
            && function
                .iter()
                .any(|(k, v)| k == "name" && v.get().starts_with('"'))
            && function
                .iter()
                .find(|(k, _)| k == "description")
                .is_none_or(|(_, v)| v.get().starts_with('"'))
    }
}

/// A chat request's `tool_choice`, which llama-server logs whole unless it's a choice it knows,
/// and whose tool it names in its error unless the request supplies that tool exactly once
/// (common/chat.cpp's `common_chat_tool_choice_parse_oaicompat`).
#[derive(Deserialize)]
struct ToolChoice {
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<Named>,
    allowed_tools: Option<AllowedTools>,
}

#[derive(Deserialize)]
struct AllowedTools {
    mode: Option<String>,
    tools: Option<Vec<ChosenTool>>,
}

#[derive(Deserialize)]
struct ChosenTool {
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<Named>,
}

/// A chat request's `response_format`, as far as llama-server reads it.
#[derive(Deserialize)]
struct ResponseFormat {
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// A function as a tool or a tool choice names it.
#[derive(Deserialize)]
struct Named {
    name: Option<String>,
}

#[derive(Deserialize)]
struct NamedTool {
    function: Option<Named>,
}

/// A chat content part, as far as llama-server reads its media: from an address, it fetches the
/// media and logs the address, and from a data URL of another than an image's, audio's, or a
/// video's type, it names the URL's start in its error.
#[derive(Deserialize)]
struct MediaPart<'a> {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(borrow)]
    image_url: Option<&'a RawValue>,
    #[serde(borrow)]
    input_audio: Option<&'a RawValue>,
    #[serde(borrow)]
    input_video: Option<&'a RawValue>,
    #[serde(borrow)]
    video_url: Option<&'a RawValue>,
}

/// Where a content part's media comes from: llama-server reads `data` before `url`, when it's text.
#[derive(Deserialize)]
struct MediaSource<'a> {
    #[serde(borrow)]
    url: Option<&'a RawValue>,
    #[serde(borrow)]
    data: Option<&'a RawValue>,
}

/// Whether media llama-server reads from `source` comes inline: a data URL of an image's, audio's,
/// or a video's type, or base64, not an address.
pub(crate) fn inline(source: &str) -> bool {
    match source.strip_prefix("data:") {
        Some(rest) => ["image/", "audio/", "video/"]
            .iter()
            .any(|kind| rest.starts_with(kind)),
        None => !source.starts_with("http") && !source.starts_with("file:"),
    }
}

impl Shaped for MediaPart<'_> {
    fn shaped(&self) -> bool {
        let text =
            |raw: Option<&RawValue>| raw.and_then(|r| serde_json::from_str::<String>(r.get()).ok());
        let source = |raw: Option<&RawValue>, data_first: bool| {
            raw.and_then(|r| serde_json::from_str::<MediaSource>(r.get()).ok())
                .and_then(|s| {
                    data_first
                        .then(|| text(s.data))
                        .flatten()
                        .or_else(|| text(s.url))
                })
                .is_none_or(|source| inline(&source))
        };
        match self.kind.as_deref() {
            Some("image_url") => source(self.image_url, false),
            Some("input_audio") => source(self.input_audio, true),
            Some("input_video") => source(self.input_video, true),
            Some("video_url") => source(self.video_url, true),
            _ => true,
        }
    }
}

/// A chat message's content, as far as llama-server reads its media.
#[derive(Deserialize)]
struct MediaMessage<'a> {
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

impl Shaped for MediaMessage<'_> {
    fn shaped(&self) -> bool {
        self.content.is_none_or(|content| {
            !content.get().starts_with('[')
                || serde_json::from_str::<All<Entry<MediaPart>>>(content.get())
                    .is_ok_and(|all| all.0)
        })
    }
}

/// The refusal of media from anywhere but inline.
pub(crate) fn not_inline() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "unsupported_input",
        "send images, audio, and video inline, as a data URL of an image's, audio's, or video's type, or base64: the engines reach no address, so media from a URL can't load",
    )
}

/// The names of the functions of chat `tools`, as llama-server reads them.
pub(crate) fn chat_tool_names(tools: Option<&str>) -> Vec<String> {
    tools
        .and_then(|tools| serde_json::from_str::<Option<Vec<NamedTool>>>(tools).ok())
        .flatten()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|tool| tool.function.and_then(|f| f.name))
        .collect()
}

/// Refuses chat messages, tools, or a tool choice of a shape llama-server would log whole as it
/// refused it, so a request's text never reaches the engine's log; a tool choice also names
/// functions among `supplied`, each once.
pub(crate) fn within_chat_shapes(
    fields: &[(String, &RawValue)],
    supplied: &[String],
) -> Result<(), Refusal> {
    let raw = |name: &str| fields.iter().find(|(k, _)| k == name).map(|(_, v)| v.get());
    let shape = |what: &str| {
        Refusal::new(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            format!("{what}, as llama-server reads them"),
        )
    };
    if raw("messages").is_some_and(|messages| {
        serde_json::from_str::<All<Entry<MediaMessage>>>(messages).is_ok_and(|all| !all.0)
    }) {
        return Err(not_inline());
    }
    if raw("messages").is_some_and(|messages| {
        !serde_json::from_str::<All<ChatMessage>>(messages).is_ok_and(|all| all.0)
    }) {
        return Err(shape(
            "messages is an array of objects, each with a role, content of text, an array of parts with a type, or null, and tool calls of type function with a named function",
        ));
    }
    if raw("tools").is_some_and(|tools| {
        tools != "null" && !serde_json::from_str::<All<ChatTool>>(tools).is_ok_and(|all| all.0)
    }) {
        return Err(shape(
            "tools is an array of tools of type function, each with a function named by text, its description text, and defer_loading true or false",
        ));
    }
    // llama-server names a response format's type in its error unless it knows it.
    if raw("response_format").is_some_and(|format| {
        format != "null"
            && !serde_json::from_str::<ResponseFormat>(format).is_ok_and(|format| {
                format.kind.is_none_or(|kind| {
                    matches!(kind.as_str(), "text" | "json_object" | "json_schema")
                })
            })
    }) {
        return Err(shape(
            "response_format is an object of type text, json_object, or json_schema",
        ));
    }
    if let Some(choice) = raw("tool_choice") {
        // Counted once, so a choice of many tools among many is checked in time linear in them.
        let mut named: HashMap<&str, usize> = HashMap::with_capacity(supplied.len());
        for name in supplied {
            *named.entry(name.as_str()).or_default() += 1;
        }
        let once = |function: Option<&Named>| {
            function
                .and_then(|f| f.name.as_deref())
                .is_some_and(|name| !name.is_empty() && named.get(name) == Some(&1))
        };
        let known = match choice.chars().next() {
            Some('"') => ["\"auto\"", "\"none\"", "\"required\""].contains(&choice),
            Some('{') => serde_json::from_str::<ToolChoice>(choice).is_ok_and(|c| {
                match (c.kind.as_deref(), c.allowed_tools) {
                    (Some("function"), _) => once(c.function.as_ref()),
                    (Some("allowed_tools"), Some(allowed)) => {
                        matches!(allowed.mode.as_deref(), Some("auto" | "required"))
                            && allowed.tools.is_some_and(|tools| {
                                tools.iter().all(|tool| {
                                    tool.kind.as_deref() == Some("function")
                                        && once(tool.function.as_ref())
                                })
                            })
                    }
                    _ => false,
                }
            }),
            _ => false,
        };
        if !known {
            return Err(shape(
                "tool_choice is auto, none, required, or an object of type function or allowed_tools naming functions among the request's tools, each named by one tool",
            ));
        }
    }
    Ok(())
}

/// What a chat request asks beyond one answer with a few alternatives per token, if anything.
pub(crate) fn beyond_one_answer<'a>(raw: impl Fn(&str) -> Option<&'a str>) -> Option<String> {
    let alternatives = |value: &str| {
        serde_json::from_str::<i64>(value).is_ok_and(|n| (0..=MAX_TOP_LOGPROBS).contains(&n))
    };
    if let Some(field) = ONE_ANSWER_FIELDS
        .iter()
        .find(|f| raw(f).is_some_and(|n| serde_json::from_str::<i64>(n).ok() != Some(1)))
    {
        Some(format!(
            "{field} is 1: a request takes one of its engine's slots"
        ))
    } else if let Some(field) = ["top_logprobs", "n_probs"]
        .iter()
        .find(|f| raw(f).is_some_and(|n| !alternatives(n)))
    {
        Some(format!(
            "{field} is an integer from 0 to {MAX_TOP_LOGPROBS}"
        ))
    } else if raw("logprobs").is_some_and(|logprobs| {
        serde_json::from_str::<bool>(logprobs).is_err() && !alternatives(logprobs)
    }) {
        Some(format!(
            "logprobs is true, false, or an integer from 0 to {MAX_TOP_LOGPROBS}"
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
