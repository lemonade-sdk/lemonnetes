//! What the gateway lets through in a request body, and what it sets itself (R10): no fields that
//! steer Lemonade's engines or their prompt cache, on the Responses API nothing that reaches a
//! stored conversation, and on the other engines' routes only the fields Lemonade documents.
//!
//! A body is never built into a tree: its top-level fields stay the raw JSON they came in, and
//! the Responses API's input items are checked one at a time, so a body takes about its own size
//! in memory however it's shaped.

mod answer;
mod chat;
mod engine;
mod media;
mod messages;
mod responses;

use std::fmt;
use std::marker::PhantomData;

use bytes::Bytes;
use http::StatusCode;
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use serde_json::error::Category;
use serde_json::value::RawValue;

use crate::refusal::Refusal;
use chat::{chat_tool_names, within_chat_shapes};
use media::within_bounds;
use messages::{SystemRole, within_messages_shapes};
use responses::{InputItems, STATEFUL_FIELDS, within_responses_shapes};

pub use answer::{Unreadable, carries_output, engine_error, for_client};
pub use engine::for_engine;
pub use media::check_form;

/// The routes that carry a request to an engine.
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

/// Top-level fields a body may have: no client sends more, and each is held while it waits.
const MAX_FIELDS: usize = 128;
/// Entries a body's tools, an `allowed_tools` choice's tools, or Messages' system blocks may hold:
/// far past what clients send, `OpenAI`'s limit of 128 functions among them, and few enough that
/// what the gateway keeps of each, at most 32 bytes, stays far under the body's own size.
const MAX_ENTRIES: usize = 10_000;

/// The deepest a body's arrays and objects may nest, since deep nesting can exhaust an engine's
/// parser; real requests, tool schemas included, nest far less.
pub(crate) const MAX_DEPTH: usize = 64;

/// A checked body, the model it names, and whether it offers tools, as agents' requests do.
pub struct Checked<'a> {
    route: Route,
    body: Body<'a>,
    pub model: String,
    pub(crate) tools: bool,
}

enum Body<'a> {
    /// The top-level fields as they came in.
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
}

/// An object's top-level fields, at most `MOST`, or why they were refused.
struct TopLevel<'a, const MOST: usize = MAX_FIELDS>(Result<Vec<(String, &'a RawValue)>, Refusal>);

impl<'de, const MOST: usize> Deserialize<'de> for TopLevel<'de, MOST> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields<const MOST: usize>;
        impl<'de, const MOST: usize> Visitor<'de> for Fields<MOST> {
            type Value = TopLevel<'de, MOST>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields: Vec<(String, &'de RawValue)> = Vec::new();
                let mut refused = None;
                while let Some(key) = map.next_key::<String>()? {
                    if refused.is_some() {
                        map.next_value::<IgnoredAny>()?;
                    } else if fields.len() == MOST {
                        refused = Some(Refusal::new(
                            StatusCode::BAD_REQUEST,
                            "too_many_fields",
                            format!("a body has at most {MOST} fields"),
                        ));
                        map.next_value::<IgnoredAny>()?;
                    } else if fields.iter().any(|(k, _)| *k == key) {
                        refused = Some(Refusal::new(
                            StatusCode::BAD_REQUEST,
                            "duplicate_field",
                            format!("{key} appears twice"),
                        ));
                        map.next_value::<IgnoredAny>()?;
                    } else {
                        fields.push((key, map.next_value()?));
                    }
                }
                Ok(TopLevel(refused.map_or(Ok(fields), Err)))
            }
        }
        deserializer.deserialize_map(Fields::<MOST>)
    }
}

fn top_level(body: &[u8]) -> Result<Vec<(String, &RawValue)>, Refusal> {
    match serde_json::from_slice::<TopLevel>(body) {
        Ok(TopLevel(fields)) => fields,
        Err(error) if error.classify() == Category::Data => Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "the body is not a JSON object",
        )),
        Err(_) => Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "invalid_json",
            "the body is not valid JSON",
        )),
    }
}

/// Whether every item of a JSON array reads as `T` and is shaped as `Shaped` says, read one item at
/// a time, so a long array isn't built.
struct All<T>(bool, PhantomData<T>);

/// A part of a chat request that llama-server would log whole, as it refused it, unless shaped.
trait Shaped {
    fn shaped(&self) -> bool;
}

impl<'de, T: Deserialize<'de> + Shaped> Deserialize<'de> for All<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Items<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de> + Shaped> Visitor<'de> for Items<T> {
            type Value = All<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an array")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self::Value, A::Error> {
                let mut all = true;
                while let Some(item) = items.next_element::<&'de RawValue>()? {
                    all &= serde_json::from_str::<T>(item.get()).is_ok_and(|item| item.shaped());
                }
                Ok(All(all, PhantomData))
            }
        }
        deserializer.deserialize_seq(Items(PhantomData))
    }
}

/// An entry of a Messages API list, which Lemonade drops, saying only that it did, unless it's an
/// object; then it's read as `T`.
struct Entry<'a, T>(&'a RawValue, PhantomData<T>);

impl<'de, T> Deserialize<'de> for Entry<'de, T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Entry(<&RawValue>::deserialize(deserializer)?, PhantomData))
    }
}

impl<'a, T: Deserialize<'a> + Shaped> Shaped for Entry<'a, T> {
    fn shaped(&self) -> bool {
        !self.0.get().starts_with('{')
            || serde_json::from_str::<T>(self.0.get()).is_ok_and(|entry| entry.shaped())
    }
}

/// Refuses JSON whose arrays and objects nest deeper than `MAX_DEPTH`, read byte by byte, so a
/// body of any depth takes no more than its scan; invalid JSON is left to the parser.
pub fn within_depth(body: &[u8]) -> Result<(), Refusal> {
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for byte in body {
        if in_string {
            match (escaped, byte) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'[' | b'{' => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return Err(Refusal::new(
                        StatusCode::BAD_REQUEST,
                        "nesting_too_deep",
                        format!("the body nests arrays and objects more than {MAX_DEPTH} deep"),
                    ));
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

/// How many entries a JSON array holds, counted without keeping any.
struct Entries(usize);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Counted;
        impl<'de> Visitor<'de> for Counted {
            type Value = Entries;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an array")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut entries: A) -> Result<Self::Value, A::Error> {
                let mut count = 0;
                while entries.next_element::<IgnoredAny>()?.is_some() {
                    count += 1;
                }
                Ok(Entries(count))
            }
        }
        deserializer.deserialize_seq(Counted)
    }
}

/// A tool choice's allowed tools, as far as their count goes.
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

/// Refuses `fields`, a body's or its `extra_params`', with one the operator sets, a grammar, or
/// one past its route's bounds.
fn within_request_rules(route: Route, checked: &[(String, &RawValue)]) -> Result<(), Refusal> {
    if let Some((field, _)) = checked.iter().find(|(k, v)| {
        (OPERATOR_FIELDS.contains(&k.as_str()) || k.ends_with("_args"))
            && !(k == "cache_prompt" && v.get() == "true")
    }) {
        return Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "operator_field",
            format!("{field} is set by the operator, not in a request"),
        ));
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

/// Checks `body` for `route`, and keeps its fields for `Checked::body_for`.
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
        })?;
    // llama-server merges `extra_params`' fields into a Responses or Messages request it
    // converts, so they meet the same rules.
    let extra = match raw("extra_params") {
        Some(value) if value.starts_with('{') => top_level(value.as_bytes())?,
        _ => Vec::new(),
    };
    for checked in [&fields, &extra] {
        within_request_rules(route, checked)?;
    }
    // Other template arguments change the prompt the engine renders, which is the operator's. In
    // extra_params, whose chat_template_kwargs llama-server puts in place of the request's, even
    // enable_thinking would undo the mode `Checked::body_for` picks the sampling for.
    let in_extra = extra.iter().any(|(k, _)| k == "chat_template_kwargs");
    if in_extra
        || raw("chat_template_kwargs").is_some_and(|kwargs| {
            !serde_json::from_str::<serde_json::Map<String, Value>>(kwargs).is_ok_and(|kwargs| {
                kwargs
                    .iter()
                    .all(|(k, v)| k == "enable_thinking" && v.is_boolean())
            })
        })
    {
        return Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "template_argument",
            "chat_template_kwargs goes only at the top level, and takes only enable_thinking, true or false: the operator sets a model's other chat template arguments with --chat-template-kwargs in its llamacpp_args",
        ));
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
            ));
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
    })
}

/// An object of `fields` as they came in, but with the value `set` gives each field it names, in
/// place, or without the field where that's `None`, and the rest of `set` after them.
fn object(fields: &[(String, &RawValue)], set: &[(&str, Option<String>)]) -> String {
    // Sized for what's written, not what came in: a large value replaced or left out would
    // otherwise stay allocated behind a short body.
    let size = fields
        .iter()
        .filter(|(k, _)| !set.iter().any(|(name, _)| name == k))
        .map(|(k, v)| k.len() + v.get().len() + 4)
        .chain(
            set.iter()
                .filter_map(|(k, raw)| Some(k.len() + raw.as_ref()?.len() + 4)),
        )
        .sum::<usize>();
    let mut out = String::with_capacity(size + 128);
    out.push('{');
    for (key, value) in fields {
        let value = match set.iter().find(|(name, _)| name == key) {
            Some((_, None)) => continue,
            Some((_, Some(raw))) => raw.as_str(),
            None => value.get(),
        };
        out.push_str(&Value::String(key.clone()).to_string());
        out.push(':');
        out.push_str(value);
        out.push(',');
    }
    for (key, raw) in set.iter().filter_map(|(name, raw)| {
        let raw = raw.as_ref()?;
        (!fields.iter().any(|(k, _)| k == name)).then_some((name, raw))
    }) {
        out.push_str(&Value::String((*key).to_owned()).to_string());
        out.push(':');
        out.push_str(raw);
        out.push(',');
    }
    if out.ends_with(',') {
        out.pop();
    }
    out.push('}');
    out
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

    /// The media type of `body_for`'s body.
    pub fn content_type(&self) -> String {
        match &self.body {
            Body::Json(_) => "application/json".to_owned(),
            Body::Form { boundary, .. } => format!("multipart/form-data; boundary={boundary}"),
        }
    }
}

#[cfg(test)]
mod tests;
