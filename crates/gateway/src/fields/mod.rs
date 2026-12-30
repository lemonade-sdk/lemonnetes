//! What the gateway lets through in a request body, and what it sets itself (R10). A body is never
//! built into a tree, so it takes about its own size in memory however it's shaped.

mod answer;
mod chat;
mod engine;
pub(crate) mod json;
mod media;
mod messages;
mod responses;

use bytes::Bytes;
use http::StatusCode;
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::refusal::Refusal;
use chat::{chat_tool_names, within_chat_shapes};
use media::within_bounds;
use messages::{SystemRole, within_messages_shapes};
use responses::{InputItems, STATEFUL_FIELDS, within_responses_shapes};

pub use answer::{Unreadable, carries_output, engine_error, for_client};
pub use engine::for_engine;
pub use json::within_depth;
pub(crate) use json::{
    All, Entries, Entry, MAX_ENTRIES, MAX_FIELDS, Shaped, TopLevel, object, top_level,
};
pub use media::check_form;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    ChatCompletions,
    Responses,
    Messages,
    Embeddings,
    Rerank,
    Transcriptions,
    Speech,
    ImageGenerations,
}

impl Route {
    pub const ALL: [Route; 8] = [
        Route::ChatCompletions,
        Route::Responses,
        Route::Messages,
        Route::Embeddings,
        Route::Rerank,
        Route::Transcriptions,
        Route::Speech,
        Route::ImageGenerations,
    ];

    /// The only fields a route takes, if it takes only some: those Lemonade's API reference lists
    /// for it, less those that load or steer an engine.
    fn served(self) -> Option<&'static [&'static str]> {
        match self {
            Route::ChatCompletions | Route::Responses | Route::Messages => None,
            Route::Embeddings => Some(&["model", "input", "encoding_format"]),
            Route::Rerank => Some(&["model", "query", "documents", "top_n"]),
            Route::Transcriptions => Some(&[
                "model",
                "file",
                "language",
                "prompt",
                "response_format",
                "temperature",
            ]),
            Route::Speech => Some(&["model", "input", "voice", "speed", "response_format"]),
            Route::ImageGenerations => Some(&[
                "model",
                "prompt",
                "size",
                "n",
                "response_format",
                "steps",
                "cfg_scale",
                "seed",
            ]),
        }
    }

    pub(crate) fn path(self) -> &'static str {
        match self {
            Route::ChatCompletions => "/v1/chat/completions",
            Route::Responses => "/v1/responses",
            Route::Messages => "/v1/messages",
            Route::Embeddings => "/v1/embeddings",
            Route::Rerank => "/v1/rerank",
            Route::Transcriptions => "/v1/audio/transcriptions",
            Route::Speech => "/v1/audio/speech",
            Route::ImageGenerations => "/v1/images/generations",
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Route::ChatCompletions => "chat_completions",
            Route::Responses => "responses",
            Route::Messages => "messages",
            Route::Embeddings => "embeddings",
            Route::Rerank => "rerank",
            Route::Transcriptions => "audio_transcriptions",
            Route::Speech => "audio_speech",
            Route::ImageGenerations => "images_generations",
        }
    }
}

/// Fields the operator owns: a request naming one is refused, so a client can't steer the engine's
/// slots, prompt cache, context, or launch arguments. `cache_prompt: true`, llama-server's
/// default, changes nothing, so it passes.
const OPERATOR_FIELDS: [&str; 6] = [
    "id_slot",
    "cache_prompt",
    "n_cache_reuse",
    "ctx_size",
    "n_ctx",
    "lora",
];

/// The only template argument a request may set, read without building any other.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OnlyEnableThinking {
    #[serde(default, rename = "enable_thinking")]
    _on: bool,
}

pub struct Checked<'a> {
    route: Route,
    body: Body<'a>,
    pub model: String,
    pub(crate) tools: bool,
    /// A field the request set that the gateway leaves out rather than refuse it.
    pub dropped: Option<&'static str>,
}

enum Body<'a> {
    Json(Vec<(String, &'a RawValue)>),
    /// A form's parts, each with its name, its file name if it's a file, and its bytes; and the
    /// boundary, which no part holds after a line break.
    Form {
        boundary: String,
        parts: Vec<(String, Option<String>, Bytes)>,
    },
}

fn field_not_served(field: &str, served: &[&str]) -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "field_not_served",
        format!(
            "{field} isn't served on this route, which takes {}",
            served.join(", ")
        ),
    )
    .param(field)
}

#[derive(Deserialize)]
struct AllowedToolsCount<'a> {
    #[serde(borrow)]
    allowed_tools: Option<ToolsCount<'a>>,
}

#[derive(Deserialize)]
struct ToolsCount<'a> {
    #[serde(borrow)]
    tools: Option<&'a RawValue>,
}

fn within_request_rules(route: Route, checked: &[(String, &RawValue)]) -> Result<(), Refusal> {
    if let Some((field, _)) = checked.iter().find(|(k, v)| {
        (OPERATOR_FIELDS.contains(&k.as_str()) || k.ends_with("_args"))
            && !(k == "cache_prompt" && v.get() == "true")
    }) {
        return Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "operator_field",
            format!("{field} is set by the operator, not in a request"),
        )
        .param(field.as_str()));
    }
    // llama-server prints a grammar it can't parse, whole, to its log, with no level to quiet it.
    if checked.iter().any(|(k, _)| k == "grammar") {
        return Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "unsupported_input",
            "grammar isn't served: llama-server would print one it can't parse to its log; send a JSON schema in response_format for structured output",
        ));
    }
    // The tools and system blocks are read into lists, so their count bounds what that takes.
    let raw = |name: &str| {
        checked
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.get())
    };
    let nested = raw("tool_choice")
        .and_then(|choice| serde_json::from_str::<AllowedToolsCount>(choice).ok())
        .and_then(|choice| choice.allowed_tools?.tools)
        .map(RawValue::get);
    for (field, array) in [
        ("tools", raw("tools")),
        ("system", raw("system")),
        ("tool_choice's allowed_tools.tools", nested),
    ] {
        if array.is_some_and(|array| {
            serde_json::from_str::<Entries>(array).is_ok_and(|entries| entries.0 > MAX_ENTRIES)
        }) {
            return Err(Refusal::new(
                StatusCode::BAD_REQUEST,
                "invalid_body",
                format!("{field} holds at most 10,000 entries"),
            ));
        }
    }
    within_bounds(route, checked)
}

pub fn check(route: Route, body: &[u8]) -> Result<Checked<'_>, Refusal> {
    within_depth(body)?;
    let fields = top_level(body)?;
    let raw = |name: &str| fields.iter().find(|(k, _)| k == name).map(|(_, v)| v.get());
    let model = raw("model")
        .and_then(|value| serde_json::from_str::<String>(value).ok())
        .filter(|model| !model.is_empty())
        .ok_or_else(|| {
            Refusal::new(
                StatusCode::BAD_REQUEST,
                "missing_model",
                "the body names no model",
            )
            .param("model")
        })?;
    // llama-server merges `extra_params`' fields into a Responses or Messages request it
    // converts, so they meet the same rules.
    let extra = match raw("extra_params") {
        Some(value) if value.starts_with('{') => top_level(value.as_bytes())?,
        _ => Vec::new(),
    };
    // The one operator field left out rather than refused: clients such as GAIA always send it,
    // and llama-server picks the slot whose cache holds the longest part of the prompt anyway.
    let dropped = fields
        .iter()
        .any(|(k, _)| k == "id_slot")
        .then_some("id_slot");
    let top: Vec<(String, &RawValue)> = fields
        .iter()
        .filter(|(k, _)| k != "id_slot")
        .cloned()
        .collect();
    for checked in [&top, &extra] {
        within_request_rules(route, checked)?;
    }
    // Other template arguments change the prompt the engine renders, which is the operator's. In
    // extra_params, whose chat_template_kwargs llama-server puts in place of the request's, even
    // enable_thinking would undo the mode `Checked::body_for` picks the sampling for.
    let in_extra = extra.iter().any(|(k, _)| k == "chat_template_kwargs");
    if in_extra
        || raw("chat_template_kwargs").is_some_and(|kwargs| {
            // A derived struct also reads from an array.
            !kwargs.starts_with('{') || serde_json::from_str::<OnlyEnableThinking>(kwargs).is_err()
        })
    {
        return Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "template_argument",
            "chat_template_kwargs goes only at the top level, and takes only enable_thinking, true or false: the operator sets a model's other chat template arguments with --chat-template-kwargs in its llamacpp_args",
        )
        .param("chat_template_kwargs"));
    }
    if let Some(served) = route.served()
        && let Some((field, _)) = fields.iter().find(|(k, _)| !served.contains(&k.as_str()))
    {
        return Err(field_not_served(field, served));
    }
    if route == Route::Responses {
        if let Some(field) = STATEFUL_FIELDS.iter().find(|f| raw(f).is_some()) {
            return Err(Refusal::new(
                StatusCode::BAD_REQUEST,
                "stored_state",
                format!("{field} reaches a stored response, which this server doesn't keep"),
            )
            .param(*field));
        }
        if let Some(input) = raw("input").filter(|v| v.starts_with('[')) {
            match serde_json::from_str::<InputItems>(input) {
                Ok(InputItems(None)) => {}
                Ok(InputItems(Some(refusal))) => return Err(refusal),
                Err(_) => {
                    return Err(Refusal::new(
                        StatusCode::BAD_REQUEST,
                        "invalid_body",
                        "each input item is a JSON object",
                    ));
                }
            }
        }
    }
    // Lemonade drops such a message; refused in these words, Claude Code sends it again without.
    let system = raw("messages")
        .filter(|v| route == Route::Messages && v.starts_with('['))
        .and_then(|messages| serde_json::from_str::<SystemRole>(messages).ok());
    if let Some(SystemRole(true)) = system {
        return Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "system_role",
            r#"Unexpected role "system": each input message role must be "user" or "assistant"; put system text in the top-level system field"#,
        ));
    }
    // After the system role's refusal, which Claude Code retries on.
    match route {
        Route::ChatCompletions => within_chat_shapes(&fields, &chat_tool_names(raw("tools")))?,
        Route::Responses => within_responses_shapes(&fields, &extra)?,
        Route::Messages => within_messages_shapes(&fields)?,
        _ => {}
    }
    // Read from the array's text, already valid JSON, so a long one isn't built.
    let tools = raw("tools")
        .and_then(|tools| tools.strip_prefix('['))
        .is_some_and(|items| !items.trim_start().starts_with(']'));
    Ok(Checked {
        route,
        body: Body::Json(fields),
        model,
        tools,
        dropped,
    })
}

impl Checked<'_> {
    /// The body to send the engine: `model` set to the engine's name in Lemonade, and on the
    /// Responses API nothing stored.
    pub fn body_for(&self, engine_model: &str) -> Vec<u8> {
        match &self.body {
            Body::Json(fields) => {
                let mut set = vec![(
                    "model",
                    Some(Value::String(engine_model.to_owned()).to_string()),
                )];
                if self.route == Route::Responses {
                    set.push(("store", Some("false".to_owned())));
                }
                set.extend(self.dropped.map(|field| (field, None)));
                object(fields, &set).into_bytes()
            }
            Body::Form { boundary, parts } => {
                let size = parts.iter().map(|(_, _, d)| d.len() + 128).sum::<usize>();
                let mut out = Vec::with_capacity(size + engine_model.len() + 128);
                for (name, file, data) in parts {
                    out.extend_from_slice(
                        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"")
                            .as_bytes(),
                    );
                    if let Some(file) = file {
                        out.extend_from_slice(
                            format!(
                                "; filename=\"{file}\"\r\nContent-Type: application/octet-stream"
                            )
                            .as_bytes(),
                        );
                    }
                    out.extend_from_slice(b"\r\n\r\n");
                    out.extend_from_slice(if name == "model" {
                        engine_model.as_bytes()
                    } else {
                        data
                    });
                    out.extend_from_slice(b"\r\n");
                }
                out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
                out
            }
        }
    }

    pub fn content_type(&self) -> String {
        match &self.body {
            Body::Json(_) => "application/json".to_owned(),
            Body::Form { boundary, .. } => format!("multipart/form-data; boundary={boundary}"),
        }
    }
}

#[cfg(test)]
mod tests;
