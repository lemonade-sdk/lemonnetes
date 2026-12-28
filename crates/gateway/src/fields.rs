//! What the gateway lets through in a request body, and what it sets itself (R10): no fields that
//! steer Lemonade's engines or their prompt cache, on the Responses API nothing that reaches a
//! stored conversation, and on the other engines' routes only the fields Lemonade documents.
//!
//! A body is never built into a tree: its top-level fields stay the raw JSON they came in, and
//! the Responses API's input items are checked one at a time, so a body takes about its own size
//! in memory however it's shaped.

use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;
use std::path::Path;

use bytes::Bytes;
use control::ThinkingSwitch;
use http::StatusCode;
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use serde_json::error::Category;
use serde_json::value::RawValue;

use crate::refusal::Refusal;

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

/// Responses API fields that reach a stored response or conversation.
const STATEFUL_FIELDS: [&str; 2] = ["previous_response_id", "conversation"];

/// Responses API input items that carry their content inline. An item without a type is a
/// message only if it has a role; otherwise, like `item_reference`, it names a stored item.
const INPUT_ITEM_TYPES: [&str; 4] = [
    "message",
    "function_call",
    "function_call_output",
    "reasoning",
];

/// Top-level fields a body may have: no client sends more, and each is held while it waits.
const MAX_FIELDS: usize = 128;
/// Entries a body's tools, an `allowed_tools` choice's tools, or Messages' system blocks may hold:
/// far past what clients send, `OpenAI`'s limit of 128 functions among them, and few enough that
/// what the gateway keeps of each, at most 32 bytes, stays far under the body's own size.
const MAX_ENTRIES: usize = 10_000;

/// An image's pixels, at most: the largest default of Lemonade's stable-diffusion.cpp models,
/// 1024 a side, since a step's work grows with them; wide and tall images share the budget.
const MAX_IMAGE_PIXELS: u32 = 1024 * 1024;

/// An image's sides step by 64, the multiple every stable-diffusion.cpp model takes, up to 2048.
const IMAGE_SIDE_STEP: u32 = 64;
const MAX_IMAGE_SIDE: u32 = 2048;

/// Sampling steps an image may take: diffusers' default, beyond the 20 that Lemonade's slowest
/// stable-diffusion.cpp models default to.
const MAX_IMAGE_STEPS: i64 = 50;

/// The name of the block in which stable-diffusion.cpp's server takes its settings inside a prompt,
/// `<sd_cpp_extra_args>{...}</sd_cpp_extra_args>`.
const SD_CPP_CONTROL: &str = "sd_cpp_extra_args";

/// Characters of text one speech request may read: `OpenAI`'s limit, which its clients keep to.
const MAX_SPEECH_CHARS: usize = 4096;

/// Speaking speeds a speech request may ask for: `OpenAI`'s range. Kokoro's audio, and the work to
/// make it, grow as the speed falls: at 0.01, one sentence took 49 s and 16.8 MB.
const SPEECH_SPEEDS: std::ops::RangeInclusive<f64> = 0.25..=4.0;

/// The deepest a body's arrays and objects may nest, since deep nesting can exhaust an engine's
/// parser; real requests, tool schemas included, nest far less.
pub(crate) const MAX_DEPTH: usize = 64;

/// The most alternatives per token a request may ask for: `OpenAI`'s maximum `top_logprobs`, since
/// each alternative costs the engine memory until the answer ends.
const MAX_TOP_LOGPROBS: i64 = 20;

/// An answer's fields that say how much of its prompt the engine's cache served or how long its
/// parts took: llama-server's `timings`, which holds `cache_n`, the `prompt_progress` it sends
/// with `return_progress`, which holds `cache`, and Lemonade's `x_lemonade_context`, which holds
/// `cached_prompt_tokens`.
const CACHE_FIELDS: [&str; 3] = ["timings", "prompt_progress", "x_lemonade_context"];

/// The fields of an answer's `usage` that count its prompt's cached tokens: chat completions'
/// `prompt_tokens_details`, the Responses API's `input_tokens_details`, and the Messages API's
/// cache counts.
const CACHE_USAGE: [&str; 4] = [
    "prompt_tokens_details",
    "input_tokens_details",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
];

/// Fields that make one request several: each must be 1, since a request takes one slot.
const ONE_ANSWER_FIELDS: [&str; 3] = ["n", "n_cmpl", "best_of"];

/// A checked body, the model it names, and whether it offers tools, as agents' requests do.
pub struct Checked<'a> {
    route: Route,
    body: Body<'a>,
    pub model: String,
    pub(crate) tools: bool,
}

/// The tokens an answer reports, or a streamed event: each count is the total so far, as a
/// stream's later events repeat it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub(crate) prompt: Option<u64>,
    pub(crate) completion: Option<u64>,
}

impl Usage {
    pub(crate) fn update(&mut self, later: Usage) {
        self.prompt = later.prompt.or(self.prompt);
        self.completion = later.completion.or(self.completion);
    }
}

/// A `usage` object, in the names of chat completions, or of the Responses and Messages APIs.
#[derive(Deserialize)]
struct Counts {
    #[serde(rename = "prompt_tokens")]
    prompt: Option<u64>,
    #[serde(rename = "completion_tokens")]
    completion: Option<u64>,
    #[serde(rename = "input_tokens")]
    input: Option<u64>,
    #[serde(rename = "output_tokens")]
    output: Option<u64>,
}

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
struct InputItems(Option<Refusal>);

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

/// What a Messages API message says about itself.
#[derive(Deserialize)]
struct Message {
    role: Option<String>,
}

/// Whether any Messages API message has the system role; messages are read one at a time and
/// dropped, and an entry that isn't a message is left for Lemonade to drop.
struct SystemRole(bool);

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
struct ChatToolCall {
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

/// A Responses API tool's type and name, which name a chat tool's function if it's of type
/// function.
#[derive(Deserialize)]
struct ResponsesNamed<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<&'a RawValue>,
    #[serde(borrow)]
    name: Option<&'a RawValue>,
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
fn inline(source: &str) -> bool {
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
fn not_inline() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "unsupported_input",
        "send images, audio, and video inline, as a data URL of an image's, audio's, or video's type, or base64: the engines reach no address, so media from a URL can't load",
    )
}

/// The names of the functions of chat `tools`, as llama-server reads them.
fn chat_tool_names(tools: Option<&str>) -> Vec<String> {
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
fn within_chat_shapes(fields: &[(String, &RawValue)], supplied: &[String]) -> Result<(), Refusal> {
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
fn within_messages_shapes(fields: &[(String, &RawValue)]) -> Result<(), Refusal> {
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

/// Refuses a Responses request whose tools, tool choice, or `extra_params` llama-server would log
/// whole as it refused the chat request it converts the request to: the tool choice goes on as it
/// came, and `extra_params`' fields replace the converted request's.
fn within_responses_shapes<'a>(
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

/// What a chat request asks beyond one answer with a few alternatives per token, if anything.
fn beyond_one_answer<'a>(raw: impl Fn(&str) -> Option<&'a str>) -> Option<String> {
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

/// Refuses a request that would start more work than its route allows, or an image request that
/// carries stable-diffusion.cpp's settings in its prompt.
fn within_bounds(route: Route, fields: &[(String, &RawValue)]) -> Result<(), Refusal> {
    let raw = |name: &str| fields.iter().find(|(k, _)| k == name).map(|(_, v)| v.get());
    // Lemonade appends its settings to an image's prompt in this block, and stable-diffusion.cpp's
    // server reads the first, so one in the prompt would replace them, bounds and all.
    if route == Route::ImageGenerations
        && let Some(prompt) = raw("prompt")
    {
        match serde_json::from_str::<String>(prompt) {
            Ok(text) if text.contains(SD_CPP_CONTROL) => {
                return Err(Refusal::new(
                    StatusCode::BAD_REQUEST,
                    "prompt_control",
                    format!(
                        "the prompt holds {SD_CPP_CONTROL}, which stable-diffusion.cpp reads as its settings"
                    ),
                ));
            }
            Ok(_) => {}
            Err(_) => {
                return Err(Refusal::new(
                    StatusCode::BAD_REQUEST,
                    "field_out_of_range",
                    "prompt is text",
                ));
            }
        }
    }
    // One Lemonade pod holds every label's engines, so no request may start more work than it
    // takes. Each bounded field is read only as the scalar it should be: a wrong type is refused
    // before any array or object in it is built.
    let beyond = match route {
        Route::ImageGenerations => {
            // Lemonade narrows both to an int, so only integers in range go on.
            if raw("n").is_some_and(|n| serde_json::from_str::<i64>(n).ok() != Some(1)) {
                Some("n is 1".to_owned())
            } else if raw("size").is_some_and(|size| {
                !serde_json::from_str::<String>(size).is_ok_and(|size| {
                    size.split_once('x')
                        .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
                        .is_some_and(|(w, h)| {
                            [w, h].iter().all(|side| {
                                (IMAGE_SIDE_STEP..=MAX_IMAGE_SIDE).contains(side)
                                    && side % IMAGE_SIDE_STEP == 0
                            }) && w * h <= MAX_IMAGE_PIXELS
                                // The size goes on as sent, so only its plain spelling.
                                && size == format!("{w}x{h}")
                        })
                })
            }) {
                Some(format!(
                    "size is WIDTHxHEIGHT, each a multiple of {IMAGE_SIDE_STEP} up to {MAX_IMAGE_SIDE}, at most {MAX_IMAGE_PIXELS} pixels in all, such as 1024x1024 or 1024x576"
                ))
            } else if raw("steps").is_some_and(|steps| {
                !serde_json::from_str::<i64>(steps)
                    .is_ok_and(|steps| (1..=MAX_IMAGE_STEPS).contains(&steps))
            }) {
                Some(format!("steps is an integer from 1 to {MAX_IMAGE_STEPS}"))
            } else {
                None
            }
        }
        Route::Speech => {
            if raw("input").is_some_and(|input| {
                !serde_json::from_str::<String>(input)
                    .is_ok_and(|text| text.chars().count() <= MAX_SPEECH_CHARS)
            }) {
                Some(format!(
                    "input is text of at most {MAX_SPEECH_CHARS} characters"
                ))
            } else if raw("speed").is_some_and(|speed| {
                !serde_json::from_str::<f64>(speed)
                    .is_ok_and(|speed| SPEECH_SPEEDS.contains(&speed))
            }) {
                Some(format!(
                    "speed is a number from {} to {}",
                    SPEECH_SPEEDS.start(),
                    SPEECH_SPEEDS.end()
                ))
            } else {
                None
            }
        }
        Route::ChatCompletions | Route::Responses | Route::Messages => beyond_one_answer(raw),
        _ => None,
    };
    match beyond {
        Some(bound) => Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "field_out_of_range",
            bound,
        )),
        None => Ok(()),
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

/// Checks a multipart form for `route`, sent with `content_type`, and keeps its parts for
/// `Checked::body_for`, which builds the form again: what reaches Lemonade is only what the gateway
/// read here.
pub async fn check_form(
    route: Route,
    content_type: Option<&str>,
    body: Bytes,
) -> Result<Checked<'static>, Refusal> {
    let invalid = || {
        Refusal::new(
            StatusCode::BAD_REQUEST,
            "invalid_form",
            "the body is not a multipart/form-data form",
        )
    };
    let served = route.served().unwrap_or_default();
    let boundary = content_type
        .and_then(|value| multer::parse_boundary(value).ok())
        .filter(|boundary| {
            boundary.len() <= 70
                && boundary
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"'()+_,-./:=?".contains(&b))
        })
        .ok_or_else(invalid)?;
    let mut form = multer::Multipart::new(
        futures::stream::once(async move { Ok::<_, std::convert::Infallible>(body) }),
        boundary.clone(),
    );
    let mut parts: Vec<(String, Option<String>, Bytes)> = Vec::new();
    while let Some(part) = form.next_field().await.map_err(|_| invalid())? {
        let name = part.name().ok_or_else(invalid)?.to_owned();
        if !served.contains(&name.as_str()) {
            return Err(field_not_served(&name, served));
        }
        if parts.iter().any(|(n, _, _)| *n == name) {
            return Err(Refusal::new(
                StatusCode::BAD_REQUEST,
                "duplicate_field",
                format!("{name} appears twice"),
            ));
        }
        // Only the extension, which is how Lemonade tells the audio's format, goes on.
        let file = part.file_name().map(|given| {
            Path::new(given)
                .extension()
                .and_then(|e| e.to_str())
                .filter(|e| e.len() <= 8 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
                .map_or_else(|| "audio".to_owned(), |e| format!("audio.{e}"))
        });
        let data = part.bytes().await.map_err(|_| invalid())?;
        parts.push((name, file, data));
    }
    let model = parts
        .iter()
        .find(|(name, file, _)| name == "model" && file.is_none())
        .and_then(|(_, _, data)| std::str::from_utf8(data).ok())
        .filter(|model| !model.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            Refusal::new(
                StatusCode::BAD_REQUEST,
                "missing_model",
                "the form names no model",
            )
        })?;
    Ok(Checked {
        route,
        body: Body::Form { boundary, parts },
        model,
        tools: false,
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

/// The usage an answer, or one streamed event's data, reports: its own, or that of the `message`
/// or `response` it carries, as Messages and Responses streams do.
pub fn usage(answer: &[u8]) -> Option<Usage> {
    if !answer.windows(7).any(|w| w == b"\"usage\"") {
        return None;
    }
    let fields = top_level(answer).ok()?;
    let usage = |fields: &[(String, &RawValue)]| {
        let (_, value) = fields.iter().find(|(key, _)| key == "usage")?;
        let counts: Counts = serde_json::from_str(value.get()).ok()?;
        Some(Usage {
            prompt: counts.prompt.or(counts.input),
            completion: counts.completion.or(counts.output),
        })
    };
    usage(&fields).or_else(|| {
        fields
            .iter()
            .filter(|(key, _)| key == "message" || key == "response")
            .find_map(|(_, value)| usage(&top_level(value.get().as_bytes()).ok()?))
    })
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
mod tests {
    use serde_json::json;

    use super::*;

    fn sent(route: Route, body: &Value) -> Value {
        let bytes = body.to_string();
        let checked = check(route, bytes.as_bytes()).unwrap();
        serde_json::from_slice(&checked.body_for("user.engine")).unwrap()
    }

    /// What reaches an engine of a model whose thinking is optional, with Qwen3.6's card's sampling.
    fn sent_switching(route: Route, body: &Value) -> Value {
        let switch = ThinkingSwitch {
            off: json!({"temperature": 0.7, "top_p": 0.8, "presence_penalty": 1.5})
                .as_object()
                .unwrap()
                .clone(),
            on: json!({"temperature": 1.0, "top_p": 0.95, "presence_penalty": 1.5})
                .as_object()
                .unwrap()
                .clone(),
        };
        let bytes = body.to_string();
        let checked = check(route, bytes.as_bytes()).unwrap();
        let sent = checked.body_for("user.engine");
        serde_json::from_slice(&for_engine(route, &sent, "user.engine", Some(&switch)).unwrap())
            .unwrap()
    }

    #[test]
    fn a_body_built_before_its_engine_was_known_names_the_engine_it_goes_to_and_nothing_else_changes()
     {
        let body = json!({"model": "m", "messages": [], "temperature": 0.2});
        for route in [Route::ChatCompletions, Route::Responses, Route::Messages] {
            let bytes = body.to_string();
            let checked = check(route, bytes.as_bytes()).unwrap();
            let built: Value = serde_json::from_slice(&checked.body_for("user.first")).unwrap();
            let sent: Value = serde_json::from_slice(
                &for_engine(route, &checked.body_for(""), "user.replacement", None).unwrap(),
            )
            .unwrap();
            let mut expected = built.clone();
            expected["model"] = json!("user.replacement");
            assert_eq!(sent, expected, "{route:?}");
        }
    }

    #[test]
    fn a_reasoning_effort_turns_an_optional_models_thinking_on_with_its_cards_sampling() {
        let chat = json!({"model": "m", "messages": [], "reasoning_effort": "high", "top_p": 0.9});
        assert_eq!(
            sent_switching(Route::ChatCompletions, &chat),
            json!({
                "model": "user.engine",
                "messages": [],
                "reasoning_effort": "high",
                "top_p": 0.9,
                "chat_template_kwargs": {"enable_thinking": true},
                "temperature": 1.0,
                "presence_penalty": 1.5,
            })
        );
        let responses = json!({"model": "m", "input": "hi", "reasoning": {"effort": "low"}});
        let sent = sent_switching(Route::Responses, &responses);
        assert_eq!(
            sent["chat_template_kwargs"],
            json!({"enable_thinking": true})
        );
        assert_eq!(sent["temperature"], json!(1.0));
    }

    #[test]
    fn an_effort_of_none_or_minimal_turns_thinking_off_with_the_cards_other_sampling() {
        for effort in ["none", "minimal"] {
            let chat = json!({"model": "m", "messages": [], "reasoning_effort": effort});
            let sent = sent_switching(Route::ChatCompletions, &chat);
            assert_eq!(
                sent["chat_template_kwargs"],
                json!({"enable_thinking": false})
            );
            assert_eq!(sent["temperature"], json!(0.7));
            assert_eq!(sent["top_p"], json!(0.8));
            let responses = json!({"model": "m", "input": "hi", "reasoning": {"effort": effort}});
            let sent = sent_switching(Route::Responses, &responses);
            assert_eq!(
                sent["chat_template_kwargs"],
                json!({"enable_thinking": false})
            );
        }
    }

    #[test]
    fn a_requests_own_enable_thinking_picks_the_mode_over_its_effort_and_gets_that_modes_sampling()
    {
        let own = json!({
            "model": "m",
            "messages": [],
            "reasoning_effort": "high",
            "chat_template_kwargs": {"enable_thinking": false},
        });
        let mut want = own.clone();
        want["model"] = json!("user.engine");
        want["temperature"] = json!(0.7);
        want["top_p"] = json!(0.8);
        want["presence_penalty"] = json!(1.5);
        assert_eq!(sent_switching(Route::ChatCompletions, &own), want);
        let on = json!({
            "model": "m",
            "messages": [],
            "top_p": 0.9,
            "chat_template_kwargs": {"enable_thinking": true},
        });
        let mut want = on.clone();
        want["model"] = json!("user.engine");
        want["temperature"] = json!(1.0);
        want["presence_penalty"] = json!(1.5);
        assert_eq!(sent_switching(Route::ChatCompletions, &on), want);
    }

    #[test]
    fn the_mode_is_the_one_lemonade_and_llama_server_will_use_and_gets_that_modes_sampling() {
        let off = |route: Route, body: &Value| {
            let sent = sent_switching(route, body);
            assert_eq!(sent["temperature"], json!(0.7), "{body}: {sent}");
            assert_eq!(sent["top_p"], json!(0.8), "{body}: {sent}");
        };
        // Lemonade turns thinking off for a chat request's own enable_thinking or thinking of false,
        // whatever its effort, and llama-server for an effort of none or off, whatever its template switch.
        for chat in [
            json!({"model": "m", "messages": [], "enable_thinking": false, "reasoning_effort": "high"}),
            json!({"model": "m", "messages": [], "thinking": false, "reasoning_effort": "high"}),
            json!({"model": "m", "messages": [], "thinking": {"type": "disabled"}, "reasoning_effort": "high"}),
            json!({"model": "m", "messages": [], "reasoning_effort": "none", "chat_template_kwargs": {"enable_thinking": true}}),
            json!({"model": "m", "messages": [], "reasoning_effort": "off"}),
        ] {
            off(Route::ChatCompletions, &chat);
        }
        off(
            Route::Responses,
            &json!({"model": "m", "input": "hi", "reasoning": {"effort": "none"}, "chat_template_kwargs": {"enable_thinking": true}}),
        );
        // Lemonade takes enable_thinking over thinking, and turns nothing on for either.
        let on = json!({"model": "m", "messages": [], "enable_thinking": true, "thinking": false, "reasoning_effort": "high"});
        assert_eq!(
            sent_switching(Route::ChatCompletions, &on)["temperature"],
            json!(1.0)
        );
    }

    #[test]
    fn requests_that_ask_for_no_mode_and_other_models_go_on_as_they_came() {
        let plain = json!({"model": "m", "messages": [], "reasoning_effort": "high"});
        let mut want = plain.clone();
        want["model"] = json!("user.engine");
        assert_eq!(sent(Route::ChatCompletions, &plain), want);
        let unasked = json!({"model": "m", "messages": []});
        let mut want = unasked.clone();
        want["model"] = json!("user.engine");
        assert_eq!(sent_switching(Route::ChatCompletions, &unasked), want);
        let messages = json!({"model": "m", "messages": [], "max_tokens": 8, "thinking": {"type": "enabled", "budget_tokens": 1024}});
        let mut want = messages.clone();
        want["model"] = json!("user.engine");
        assert_eq!(sent_switching(Route::Messages, &messages), want);
        // Lemonade drops a Messages request's chat template arguments, so its engine's own mode stands.
        let kwargs = json!({"model": "m", "messages": [], "max_tokens": 8, "chat_template_kwargs": {"enable_thinking": true}});
        let mut want = kwargs.clone();
        want["model"] = json!("user.engine");
        assert_eq!(sent_switching(Route::Messages, &kwargs), want);
    }

    fn refused(route: Route, body: &str) -> &'static str {
        match check(route, body.as_bytes()) {
            Ok(_) => "",
            Err(refusal) => refusal.code,
        }
    }

    #[test]
    fn chat_goes_to_the_engine_as_it_came_but_for_the_model() {
        let body = json!({"model": "Qwen3-0.6B", "messages": [], "temperature": 0});
        assert_eq!(
            check(Route::ChatCompletions, body.to_string().as_bytes())
                .unwrap()
                .model,
            "Qwen3-0.6B"
        );
        assert_eq!(
            sent(Route::ChatCompletions, &body),
            json!({"model": "user.engine", "messages": [], "temperature": 0})
        );
    }

    #[test]
    fn a_cache_salt_and_n_discard_go_to_the_engine() {
        let body = json!({"model": "m", "messages": [], "cache_salt": "s", "n_discard": -1});
        let mut expected = body.clone();
        expected["model"] = json!("user.engine");
        assert_eq!(sent(Route::ChatCompletions, &body), expected);
    }

    #[test]
    fn responses_are_never_stored() {
        let sent = sent(
            Route::Responses,
            &json!({"model": "m", "input": "hi", "store": true}),
        );
        assert_eq!(
            sent,
            json!({"model": "user.engine", "input": "hi", "store": false})
        );
    }

    #[test]
    fn a_requests_chat_template_arguments_take_only_enable_thinking() {
        for route in [Route::ChatCompletions, Route::Responses, Route::Messages] {
            for kwargs in [
                r#"{"preserve_thinking": true}"#,
                r#"{"enable_thinking": true, "preserve_thinking": true}"#,
                r#"{"enable_thinking": "true"}"#,
                r#""enable_thinking""#,
            ] {
                let body = format!(r#"{{"model": "m", "chat_template_kwargs": {kwargs}}}"#);
                assert_eq!(refused(route, &body), "template_argument", "{kwargs}");
            }
            for kwargs in [
                r#"{"enable_thinking": true}"#,
                r#"{"enable_thinking": false}"#,
            ] {
                let body = format!(r#"{{"model": "m", "chat_template_kwargs": {kwargs}}}"#);
                assert_eq!(refused(route, &body), "", "{kwargs}");
            }
        }
    }

    #[test]
    fn operator_fields_are_refused_on_every_route() {
        for route in [Route::ChatCompletions, Route::Responses, Route::Messages] {
            for field in [
                "id_slot",
                "cache_prompt",
                "n_cache_reuse",
                "ctx_size",
                "n_ctx",
                "lora",
                "llamacpp_args",
            ] {
                let body = format!(r#"{{"model": "m", "input": "hi", "{field}": 1}}"#);
                assert_eq!(refused(route, &body), "operator_field", "{field}");
            }
            for (value, code) in [("false", "operator_field"), ("true", "")] {
                let body = format!(r#"{{"model": "m", "input": "hi", "cache_prompt": {value}}}"#);
                assert_eq!(refused(route, &body), code, "cache_prompt {value}");
            }
        }
    }

    #[test]
    fn a_body_sent_on_is_allocated_for_what_it_holds_not_what_came_in() {
        let body = format!(
            r#"{{"model": "m", "input": "hi", "store": "{}"}}"#,
            "x".repeat(15 << 20)
        );
        let checked = check(Route::Responses, body.as_bytes()).unwrap();
        let sent = checked.body_for("user.engine");
        assert_eq!(
            sent,
            br#"{"model":"user.engine","input":"hi","store":false}"#.to_vec()
        );
        assert!(
            sent.capacity() < 4096,
            "{} bytes allocated",
            sent.capacity()
        );
    }

    #[test]
    fn extra_params_meet_the_top_levels_rules_and_other_nested_copies_pass_inert() {
        for route in [Route::ChatCompletions, Route::Responses, Route::Messages] {
            for (extra, code) in [
                (r#"{"id_slot": 0}"#, "operator_field"),
                (r#"{"cache_prompt": false}"#, "operator_field"),
                (r#"{"n_cache_reuse": 256}"#, "operator_field"),
                (r#"{"lora": [{"id": 0, "scale": 1}]}"#, "operator_field"),
                (r#"{"llamacpp_args": "-np 1"}"#, "operator_field"),
                (r#"{"n_cmpl": 2}"#, "field_out_of_range"),
                (r#"{"n_probs": 1000}"#, "field_out_of_range"),
                (r#"{"id_slot": 0, "id_slot": 1}"#, "duplicate_field"),
                (r#"{"seed": 7, "min_p": 0.1, "cache_prompt": true}"#, ""),
                ("[1]", ""),
                (
                    r#"{"chat_template_kwargs": {"tools": []}}"#,
                    "template_argument",
                ),
                (
                    r#"{"chat_template_kwargs": {"enable_thinking": true}}"#,
                    "template_argument",
                ),
            ] {
                let body = format!(r#"{{"model": "m", "input": "hi", "extra_params": {extra}}}"#);
                assert_eq!(refused(route, &body), code, "{extra}");
            }
            // A template argument other than enable_thinking is refused for itself.
            let kwargs = r#"{"model": "m", "input": "hi", "chat_template_kwargs": {"id_slot": 0}}"#;
            assert_eq!(refused(route, kwargs), "template_argument");
            // llama-server reads these only at the top level, or in extra_params.
            for nested in [
                r#""messages": [{"role": "user", "content": "hi", "id_slot": 0}]"#,
                r#""metadata": {"n_cmpl": 2}"#,
                r#""stream_options": {"cache_prompt": false}"#,
            ] {
                let body = format!(r#"{{"model": "m", "input": "hi", {nested}}}"#);
                assert_eq!(refused(route, &body), "", "{nested}");
            }
        }
    }

    #[test]
    fn messages_go_to_the_engine_as_they_came_but_for_the_model() {
        let body = json!({
            "model": "Qwen3-0.6B",
            "max_tokens": 64,
            "thinking": {"type": "enabled", "budget_tokens": 1024},
            "metadata": {"user_id": "alice"},
            "container": "container_1",
            "system": [{"type": "text", "text": "Be brief.", "cache_control": {"type": "ephemeral"}}],
            "messages": [{"role": "user", "content": [{"type": "document", "source": {"type": "text", "data": "42"}}]}]
        });
        let mut expected = body.clone();
        expected["model"] = json!("user.engine");
        assert_eq!(sent(Route::Messages, &body), expected);
    }

    #[test]
    fn a_message_with_the_system_role_is_refused_in_the_words_claude_code_retries_on() {
        let body = r#"{"model": "m", "messages": [
            "not a message",
            {"role": "user", "content": "hi"},
            {"role": "system", "content": "Be brief."}
        ]}"#;
        let refusal = check(Route::Messages, body.as_bytes()).err().unwrap();
        assert_eq!(refusal.code, "system_role");
        assert!(
            refusal.message.contains("Unexpected role"),
            "{}",
            refusal.message
        );
        assert!(
            refusal.message.contains("input message role"),
            "{}",
            refusal.message
        );
        let chat = r#"{"model": "m", "messages": [{"role": "system", "content": "Be brief."}]}"#;
        assert_eq!(refused(Route::ChatCompletions, chat), "");
        let top = r#"{"model": "m", "system": "Be brief.", "messages": ["hi", 1]}"#;
        assert_eq!(refused(Route::Messages, top), "");
    }

    #[test]
    fn the_other_engines_routes_take_only_the_fields_lemonade_lists_for_them() {
        for (route, body) in [
            (
                Route::Embeddings,
                json!({"model": "m", "input": ["a", "b"], "encoding_format": "base64"}),
            ),
            (
                Route::Rerank,
                json!({"model": "m", "query": "q", "documents": ["a", "b"], "top_n": 1}),
            ),
            (
                Route::Speech,
                json!({"model": "m", "input": "hi", "voice": "af_sky", "speed": 1.0, "response_format": "pcm"}),
            ),
            (
                Route::ImageGenerations,
                json!({"model": "m", "prompt": "an apple", "size": "256x256", "n": 1, "response_format": "b64_json", "steps": 1, "cfg_scale": 1.0, "seed": 7}),
            ),
        ] {
            let mut expected = body.clone();
            expected["model"] = json!("user.engine");
            assert_eq!(sent(route, &body), expected, "{route:?}");
        }
        for (route, field) in [
            (Route::Embeddings, "dimensions"),
            (Route::Embeddings, "embd_normalize"),
            (Route::Rerank, "return_documents"),
            (Route::Speech, "reference_wav_b64"),
            (Route::Speech, "stream"),
            (Route::ImageGenerations, "image"),
        ] {
            let body = format!(r#"{{"model": "m", "{field}": 1}}"#);
            assert_eq!(
                refused(route, &body),
                "field_not_served",
                "{route:?} {field}"
            );
        }
        assert_eq!(
            refused(Route::Embeddings, r#"{"model": "m", "ctx_size": 1}"#),
            "operator_field"
        );
    }

    #[test]
    fn an_image_or_speech_request_beyond_one_pods_share_of_work_is_refused() {
        for (route, body) in [
            (
                Route::ImageGenerations,
                r#"{"model": "m", "prompt": "p", "n": 2}"#,
            ),
            (
                Route::ImageGenerations,
                r#"{"model": "m", "prompt": "p", "size": "4096x4096"}"#,
            ),
            (
                Route::ImageGenerations,
                r#"{"model": "m", "prompt": "p", "size": 512}"#,
            ),
            (
                Route::ImageGenerations,
                r#"{"model": "m", "prompt": "p", "steps": 51}"#,
            ),
            (
                Route::ImageGenerations,
                r#"{"model": "m", "prompt": "p", "n": 0}"#,
            ),
            (
                Route::ImageGenerations,
                r#"{"model": "m", "prompt": "p", "n": 1.5}"#,
            ),
            (
                Route::ImageGenerations,
                r#"{"model": "m", "prompt": "p", "n": "8"}"#,
            ),
            (
                Route::ImageGenerations,
                r#"{"model": "m", "prompt": "p", "steps": 0}"#,
            ),
            (
                Route::ImageGenerations,
                r#"{"model": "m", "prompt": "p", "steps": 4.5}"#,
            ),
            // As an int, Lemonade reads this as 1,000 steps.
            (
                Route::ImageGenerations,
                r#"{"model": "m", "prompt": "p", "steps": -4294966296}"#,
            ),
            (
                Route::ImageGenerations,
                r#"{"model": "m", "prompt": "p", "steps": 4294967297}"#,
            ),
        ] {
            assert_eq!(refused(route, body), "field_out_of_range", "{body}");
        }
        let many = format!("[{}0]", "0,".repeat(4 << 20));
        for (route, field) in [
            (Route::Speech, "input"),
            (Route::ImageGenerations, "size"),
            (Route::ImageGenerations, "steps"),
        ] {
            let body = format!(r#"{{"model": "m", "{field}": {many}}}"#);
            assert_eq!(refused(route, &body), "field_out_of_range", "{field}");
        }
        let within = r#"{"model": "m", "prompt": "p", "n": 1, "size": "1024x1024", "steps": 50}"#;
        assert_eq!(refused(Route::ImageGenerations, within), "");
        let speech = |chars: usize| json!({"model": "m", "input": "é".repeat(chars)}).to_string();
        for speed in ["0", "0.01", "0.24", "4.01", "-1", "\"1\"", "[1]"] {
            let body = format!(r#"{{"model": "m", "input": "hi", "speed": {speed}}}"#);
            assert_eq!(
                refused(Route::Speech, &body),
                "field_out_of_range",
                "{speed}"
            );
        }
        for speed in ["0.25", "1", "4.0"] {
            let body = format!(r#"{{"model": "m", "input": "hi", "speed": {speed}}}"#);
            assert_eq!(refused(Route::Speech, &body), "", "{speed}");
        }
        assert_eq!(refused(Route::Speech, &speech(MAX_SPEECH_CHARS)), "");
        assert_eq!(
            refused(Route::Speech, &speech(MAX_SPEECH_CHARS + 1)),
            "field_out_of_range"
        );
    }

    #[test]
    fn an_image_of_any_shape_within_the_pixel_budget_is_served_and_others_refused() {
        let size = |size: &str| json!({"model": "m", "prompt": "p", "size": size}).to_string();
        for within in [
            "64x64", "256x256", "1024x576", "576x1024", "768x1344", "2048x512",
        ] {
            assert_eq!(
                refused(Route::ImageGenerations, &size(within)),
                "",
                "{within}"
            );
        }
        for beyond in [
            "1024x1088",
            "2048x1024",
            "4096x64",
            "1000x1000",
            "0x0",
            "-64x64",
            "+64x64",
            "0064x064",
            "1024X1024",
            "1024x1024x1",
            "x",
            "",
        ] {
            assert_eq!(
                refused(Route::ImageGenerations, &size(beyond)),
                "field_out_of_range",
                "{beyond}"
            );
        }
    }

    #[test]
    fn a_body_nested_deeper_than_max_depth_is_refused_on_every_route_by_a_scan_without_recursion() {
        let nested = |depth: usize| {
            format!(
                r#"{{"model": "m", "messages": [], "input": "hi", "x": {}{}}}"#,
                "[".repeat(depth - 1),
                "]".repeat(depth - 1)
            )
        };
        for route in Route::ALL {
            if route == Route::Transcriptions {
                continue;
            }
            let served = route.served().is_none();
            let within = refused(route, &nested(MAX_DEPTH));
            assert!(within != "nesting_too_deep", "{route:?}");
            assert!(!served || within.is_empty(), "{route:?}: {within}");
            for depth in [MAX_DEPTH + 1, 100_000] {
                assert_eq!(
                    refused(route, &nested(depth)),
                    "nesting_too_deep",
                    "{route:?} {depth}"
                );
            }
        }
        let quoted = format!(
            r#"{{"model": "m", "x": "{}\"{}", "y": [{{}}]}}"#,
            "[".repeat(1000),
            "{".repeat(1000)
        );
        assert_eq!(within_depth(quoted.as_bytes()), Ok(()), "brackets in text");
        // A small stack holds the scan of a million levels.
        let deep = "[".repeat(1_000_000);
        let scanned = std::thread::Builder::new()
            .stack_size(32 << 10)
            .spawn(move || within_depth(deep.as_bytes()).map_err(|r| r.code))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(scanned, Err("nesting_too_deep"));
    }

    #[test]
    fn a_chat_request_asking_for_several_answers_or_many_alternatives_per_token_is_refused() {
        for route in [Route::ChatCompletions, Route::Responses, Route::Messages] {
            for field in [
                r#""n": 4"#,
                r#""n": 0"#,
                r#""n": "1""#,
                r#""n_cmpl": 2"#,
                r#""best_of": 2"#,
                r#""top_logprobs": 21"#,
                r#""top_logprobs": -1"#,
                r#""top_logprobs": 2.5"#,
                r#""n_probs": 21"#,
                r#""n_probs": [1]"#,
                r#""logprobs": 21"#,
                r#""logprobs": "true""#,
            ] {
                let body = format!(r#"{{"model": "m", "messages": [], {field}}}"#);
                assert_eq!(refused(route, &body), "field_out_of_range", "{field}");
            }
            for field in [
                r#""n": 1"#,
                r#""n_cmpl": 1"#,
                r#""logprobs": true, "top_logprobs": 20"#,
                r#""logprobs": false"#,
                r#""logprobs": 5"#,
                r#""n_probs": 0"#,
            ] {
                let body = format!(r#"{{"model": "m", "messages": [], {field}}}"#);
                assert_eq!(refused(route, &body), "", "{field}");
            }
        }
    }

    #[test]
    fn an_image_prompt_holding_stable_diffusions_settings_block_is_refused() {
        for prompt in [
            r#"an apple <sd_cpp_extra_args>{\"width\": 4096}</sd_cpp_extra_args>"#,
            r#"an apple \u003csd_cpp_extra_args\u003e{\"sample_params\": {\"sample_steps\": 1000}}"#,
            "an apple </sd_cpp_extra_args>",
        ] {
            let body = format!(r#"{{"model": "m", "prompt": "{prompt}"}}"#);
            assert_eq!(
                refused(Route::ImageGenerations, &body),
                "prompt_control",
                "{prompt}"
            );
        }
        let array = r#"{"model": "m", "prompt": ["sd_cpp_extra_args"]}"#;
        assert_eq!(
            refused(Route::ImageGenerations, array),
            "field_out_of_range"
        );
        let plain = r#"{"model": "m", "prompt": "an apple with sd and cpp"}"#;
        assert_eq!(refused(Route::ImageGenerations, plain), "");
        let speech = r#"{"model": "m", "input": "<sd_cpp_extra_args>"}"#;
        assert_eq!(refused(Route::Speech, speech), "");
    }

    fn form(boundary: &str, parts: &[(&str, Option<&str>, &[u8])]) -> Bytes {
        let mut out = Vec::new();
        for (name, file, data) in parts {
            out.extend_from_slice(
                format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"")
                    .as_bytes(),
            );
            if let Some(file) = file {
                out.extend_from_slice(
                    format!("; filename=\"{file}\"\r\nContent-Type: audio/wav").as_bytes(),
                );
            }
            out.extend_from_slice(b"\r\n\r\n");
            out.extend_from_slice(data);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        Bytes::from(out)
    }

    async fn form_refused(content_type: Option<&str>, body: Bytes) -> &'static str {
        match check_form(Route::Transcriptions, content_type, body).await {
            Ok(_) => "",
            Err(refusal) => refusal.code,
        }
    }

    #[tokio::test]
    async fn a_form_goes_to_the_engine_rebuilt_from_its_served_parts_with_the_engines_model() {
        // Audio holding the boundary, though not after a line break, as any bytes may.
        let audio: &[u8] = b"RIFF--b0\r\n-\x00\xff";
        let body = form(
            "b0",
            &[
                ("model", None, b"Whisper-Tiny"),
                ("file", Some("../../etc/speech.wav"), audio),
                ("language", None, b"en"),
            ],
        );
        let content_type = "multipart/form-data; boundary=b0";
        let checked = check_form(Route::Transcriptions, Some(content_type), body)
            .await
            .unwrap();
        assert_eq!(checked.model, "Whisper-Tiny");
        assert_eq!(checked.content_type(), content_type);
        let sent = checked.body_for("user.engine");
        let mut read = multer::Multipart::new(
            futures::stream::once(
                async move { Ok::<_, std::convert::Infallible>(Bytes::from(sent)) },
            ),
            "b0",
        );
        let mut parts = Vec::new();
        while let Some(part) = read.next_field().await.unwrap() {
            let name = part.name().unwrap().to_owned();
            let file = part.file_name().map(str::to_owned);
            parts.push((name, file, part.bytes().await.unwrap()));
        }
        assert_eq!(
            parts,
            [
                ("model".to_owned(), None, Bytes::from_static(b"user.engine")),
                (
                    "file".to_owned(),
                    Some("audio.wav".to_owned()),
                    Bytes::from_static(audio)
                ),
                ("language".to_owned(), None, Bytes::from_static(b"en")),
            ]
        );
    }

    #[tokio::test]
    async fn a_form_with_a_part_not_served_twice_or_without_a_model_is_refused() {
        let content_type = Some("multipart/form-data; boundary=b0");
        for (parts, code) in [
            (
                &[
                    ("model", None, &b"m"[..]),
                    ("file_path", None, b"/etc/passwd"),
                ][..],
                "field_not_served",
            ),
            (
                &[("model", None, &b"m"[..]), ("model", None, b"other")][..],
                "duplicate_field",
            ),
            (
                &[("file", Some("a.wav"), &b"RIFF"[..])][..],
                "missing_model",
            ),
            (&[("model", Some("m.wav"), &b"m"[..])][..], "missing_model"),
        ] {
            assert_eq!(form_refused(content_type, form("b0", parts)).await, code);
        }
        let body = form("b0", &[("model", None, b"m")]);
        for content_type in [
            None,
            Some("application/json"),
            Some("multipart/form-data; boundary=\"b 0\""),
        ] {
            assert_eq!(
                form_refused(content_type, body.clone()).await,
                "invalid_form"
            );
        }
        assert_eq!(
            form_refused(content_type, Bytes::from_static(b"not a form")).await,
            "invalid_form"
        );
    }

    #[tokio::test]
    async fn a_form_of_many_parts_or_many_headers_is_refused_at_the_first_part_it_cant_take() {
        let content_type = Some("multipart/form-data; boundary=b0");
        let many: Vec<(&str, Option<&str>, &[u8])> = std::iter::once(("model", None, &b"m"[..]))
            .chain(std::iter::repeat_n(
                ("file", Some("a.wav"), &b"RIFF"[..]),
                100_000,
            ))
            .collect();
        let unserved: Vec<(&str, Option<&str>, &[u8])> =
            std::iter::repeat_n(("x", None, &b"1"[..]), 100_000).collect();
        let mut headers = b"--b0\r\nContent-Disposition: form-data; name=\"model\"\r\n".to_vec();
        for n in 0..10_000 {
            headers.extend_from_slice(format!("X-{n}: 1\r\n").as_bytes());
        }
        headers.extend_from_slice(b"\r\nm\r\n--b0--\r\n");
        for (body, code) in [
            (form("b0", &many), "duplicate_field"),
            (form("b0", &unserved), "field_not_served"),
            (Bytes::from(headers), "invalid_form"),
        ] {
            let started = std::time::Instant::now();
            assert_eq!(form_refused(content_type, body).await, code);
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
        }
    }

    #[test]
    fn stored_state_is_refused_on_the_responses_api() {
        for body in [
            r#"{"model": "m", "previous_response_id": "resp_1"}"#,
            r#"{"model": "m", "conversation": "conv_1"}"#,
            r#"{"model": "m", "input": [{"type": "item_reference", "id": "msg_1"}]}"#,
            r#"{"model": "m", "input": [{"id": "msg_1"}]}"#,
        ] {
            assert_eq!(refused(Route::Responses, body), "stored_state", "{body}");
        }
    }

    #[test]
    fn input_items_with_their_content_are_served_and_other_types_refused() {
        let body = r#"{"model": "m", "input": [
            {"role": "user", "content": "hi"},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
            {"type": "function_call_output", "call_id": "c", "output": "42"}
        ]}"#;
        assert_eq!(refused(Route::Responses, body), "");
        let body = r#"{"model": "m", "input": [{"type": "image_generation_call", "id": "x"}]}"#;
        assert_eq!(refused(Route::Responses, body), "unsupported_input");
    }

    #[test]
    fn a_body_without_a_model_or_not_an_object_or_not_json_is_refused() {
        assert_eq!(
            refused(Route::ChatCompletions, r#"{"messages": []}"#),
            "missing_model"
        );
        assert_eq!(refused(Route::ChatCompletions, "[1]"), "invalid_body");
        assert_eq!(refused(Route::ChatCompletions, "{"), "invalid_json");
    }

    #[test]
    fn a_field_given_twice_or_too_many_fields_are_refused() {
        assert_eq!(
            refused(
                Route::ChatCompletions,
                r#"{"model": "m", "temperature": 0, "temperature": 1}"#
            ),
            "duplicate_field"
        );
        let many = (0..=MAX_FIELDS)
            .map(|i| format!(r#","f{i}":0"#))
            .collect::<Vec<_>>()
            .concat();
        let body = format!(r#"{{"model": "m"{many}}}"#);
        assert_eq!(refused(Route::ChatCompletions, &body), "too_many_fields");
    }

    #[test]
    fn a_responses_body_of_the_most_fields_takes_its_cards_sampling_after_store_is_added() {
        let mut body = json!({"model": "m", "reasoning": {"effort": "high"}});
        for i in 2..MAX_FIELDS {
            body[format!("f{i}")] = json!(0);
        }
        let sent = sent_switching(Route::Responses, &body);
        assert_eq!(sent.as_object().unwrap().len(), MAX_FIELDS + 5);
        assert_eq!(sent["store"], json!(false));
        assert_eq!(sent["temperature"], json!(1.0));
    }

    #[test]
    fn a_grammar_which_llama_server_prints_whole_if_it_cant_parse_it_is_refused() {
        for (route, body) in [
            (
                Route::ChatCompletions,
                json!({"model": "m", "messages": [], "grammar": "root ::= \"secret"}),
            ),
            (
                Route::Responses,
                json!({"model": "m", "input": "hi", "grammar": "root ::= \"secret"}),
            ),
            (
                Route::Responses,
                json!({"model": "m", "input": "hi", "extra_params": {"grammar": "root ::= \"secret"}}),
            ),
        ] {
            assert_eq!(
                refused(route, &body.to_string()),
                "unsupported_input",
                "{body}"
            );
        }
    }

    #[test]
    fn media_from_anywhere_but_inline_is_refused() {
        let chat =
            |part: Value| json!({"model": "m", "messages": [{"role": "user", "content": [part]}]});
        let responses =
            |part: Value| json!({"model": "m", "input": [{"role": "user", "content": [part]}]});
        let output = |part: Value| json!({"model": "m", "input": [{"type": "function_call_output", "call_id": "1", "output": [part]}]});
        for fine in [
            chat(json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}})),
            chat(json!({"type": "input_audio", "input_audio": {"data": "AA==", "format": "wav"}})),
            chat(
                json!({"type": "input_audio", "input_audio": {"data": "data:audio/wav;base64,AA=="}}),
            ),
            chat(json!({"type": "video_url", "video_url": {"url": "data:video/mp4;base64,AA=="}})),
            chat(json!({"type": "text", "text": "https://example.com"})),
            responses(json!({"type": "input_image", "image_url": "data:image/jpeg;base64,AA=="})),
            output(json!({"type": "input_image", "image_url": "data:image/jpeg;base64,AA=="})),
        ] {
            let route = if fine["messages"].is_null() {
                Route::Responses
            } else {
                Route::ChatCompletions
            };
            assert_eq!(refused(route, &fine.to_string()), "", "{fine}");
        }
        for (route, body) in [
            (
                Route::ChatCompletions,
                chat(
                    json!({"type": "image_url", "image_url": {"url": "https://example.com/secret.png"}}),
                ),
            ),
            (
                Route::ChatCompletions,
                chat(json!({"type": "image_url", "image_url": {"url": "data:secret,AA=="}})),
            ),
            (
                Route::ChatCompletions,
                chat(json!({"type": "image_url", "image_url": {"url": "file:///secret"}})),
            ),
            (
                Route::ChatCompletions,
                chat(
                    json!({"type": "input_audio", "input_audio": {"url": "http://example.com/secret.wav"}}),
                ),
            ),
            (
                Route::ChatCompletions,
                chat(
                    json!({"type": "input_audio", "input_audio": {"data": 7, "url": "http://example.com/secret.wav"}}),
                ),
            ),
            (
                Route::ChatCompletions,
                chat(
                    json!({"type": "input_video", "input_video": {"url": "https://example.com/secret.mp4"}}),
                ),
            ),
            (
                Route::Responses,
                responses(
                    json!({"type": "input_image", "image_url": "https://example.com/secret.png"}),
                ),
            ),
            (
                Route::Responses,
                output(json!({"type": "input_image", "image_url": "data:secret,AA=="})),
            ),
            (
                Route::Responses,
                json!({"model": "m", "input": "hi", "extra_params": {"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "https://example.com/secret.png"}}]}]}}),
            ),
        ] {
            assert_eq!(
                refused(route, &body.to_string()),
                "unsupported_input",
                "{body}"
            );
        }
    }

    #[test]
    fn a_response_format_of_a_type_llama_server_would_name_in_its_error_is_refused() {
        for format in [
            json!(null),
            json!({"type": "text"}),
            json!({"type": "json_object"}),
            json!({"type": "json_schema", "json_schema": {"name": "a", "schema": {"type": "object"}}}),
        ] {
            let chat = json!({"model": "m", "messages": [], "response_format": format});
            assert_eq!(
                refused(Route::ChatCompletions, &chat.to_string()),
                "",
                "{chat}"
            );
            let responses = json!({"model": "m", "input": "hi", "response_format": format, "extra_params": {"response_format": format}});
            assert_eq!(
                refused(Route::Responses, &responses.to_string()),
                "",
                "{responses}"
            );
        }
        for format in [
            json!({"type": "secret"}),
            json!("secret"),
            json!({"type": 7}),
        ] {
            let chat = json!({"model": "m", "messages": [], "response_format": format});
            assert_eq!(
                refused(Route::ChatCompletions, &chat.to_string()),
                "invalid_body",
                "{chat}"
            );
            // llama-server copies a Responses request's response_format on, and extra_params' over it.
            for responses in [
                json!({"model": "m", "input": "hi", "response_format": format}),
                json!({"model": "m", "input": "hi", "extra_params": {"response_format": format}}),
            ] {
                assert_eq!(
                    refused(Route::Responses, &responses.to_string()),
                    "invalid_body",
                    "{responses}"
                );
            }
        }
    }

    #[test]
    fn an_array_of_more_entries_than_any_client_sends_is_refused_before_it_is_read_into_memory() {
        // 16 MiB of empty objects: over 5 million entries, each of which the gateway would keep in
        // a list of up to 32 bytes an entry, past the body's own size.
        let empties = format!("[{}{{}}]", "{},".repeat((16 << 20) / 3));
        let allowed = format!(
            r#"{{"type": "allowed_tools", "allowed_tools": {{"mode": "auto", "tools": {empties}}}}}"#
        );
        for (route, body) in [
            (
                Route::ChatCompletions,
                format!(r#"{{"model": "m", "messages": [], "tools": {empties}}}"#),
            ),
            (
                Route::ChatCompletions,
                format!(r#"{{"model": "m", "messages": [], "tool_choice": {allowed}}}"#),
            ),
            (
                Route::Responses,
                format!(r#"{{"model": "m", "input": "hi", "tools": {empties}}}"#),
            ),
            (
                Route::Responses,
                format!(
                    r#"{{"model": "m", "input": "hi", "extra_params": {{"tools": {empties}}}}}"#
                ),
            ),
            (
                Route::Messages,
                format!(r#"{{"model": "m", "max_tokens": 8, "messages": [], "tools": {empties}}}"#),
            ),
            (
                Route::Messages,
                format!(
                    r#"{{"model": "m", "max_tokens": 8, "messages": [], "system": {empties}}}"#
                ),
            ),
        ] {
            let refusal = check(route, body.as_bytes()).err().unwrap();
            assert_eq!(refusal.code, "invalid_body", "{}", refusal.message);
            assert!(
                refusal.message.contains("at most 10,000"),
                "{}",
                refusal.message
            );
        }
        let most = vec![r#"{"type": "text", "text": "a"}"#; MAX_ENTRIES].join(",");
        let body =
            format!(r#"{{"model": "m", "max_tokens": 8, "messages": [], "system": [{most}]}}"#);
        assert_eq!(refused(Route::Messages, &body), "");
    }

    #[test]
    fn a_tool_choice_among_many_tools_is_checked_in_time_linear_in_them() {
        // The most tools a request holds, and an allowed_tools choice of each: 100 million name
        // comparisons if each choice were checked against every tool.
        let count = MAX_ENTRIES;
        let tools: Vec<Value> = (0..count)
            .map(|n| json!({"type": "function", "function": {"name": format!("f{n}")}}))
            .collect();
        let body = json!({
            "model": "m",
            "messages": [],
            "tools": tools,
            "tool_choice": {"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": tools}},
        })
        .to_string();
        let (sent, checked) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            _ = sent.send(refused(Route::ChatCompletions, &body));
        });
        let code = checked
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the check took longer than 20 s");
        assert_eq!(code, "");
    }

    #[test]
    fn a_chat_tool_choice_naming_a_function_not_supplied_once_is_refused() {
        let tool = |name: &str| json!({"type": "function", "function": {"name": name}});
        for choice in [
            json!("none"),
            json!("required"),
            json!({"type": "function", "function": {"name": "f"}}),
            json!({"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [{"type": "function", "function": {"name": "f"}}]}}),
            json!({"type": "allowed_tools", "allowed_tools": {"mode": "required", "tools": [{"type": "function", "function": {"name": "f"}}, {"type": "function", "function": {"name": "g"}}]}}),
        ] {
            let body = json!({"model": "m", "messages": [], "tools": [tool("f"), tool("g")], "tool_choice": choice});
            assert_eq!(
                refused(Route::ChatCompletions, &body.to_string()),
                "",
                "{body}"
            );
        }
        // llama-server names a chosen tool the request doesn't supply exactly once in its error.
        for (tools, choice) in [
            (
                json!(null),
                json!({"type": "function", "function": {"name": "secret"}}),
            ),
            (
                json!([tool("f")]),
                json!({"type": "function", "function": {"name": "secret"}}),
            ),
            (
                json!([tool("f"), tool("f")]),
                json!({"type": "function", "function": {"name": "f"}}),
            ),
            (
                json!([tool("f")]),
                json!({"type": "function", "function": {"name": ""}}),
            ),
            (
                json!([tool("f")]),
                json!({"type": "function", "function": {"name": 7}}),
            ),
            (json!([tool("f")]), json!({"type": "function", "name": "f"})),
            (
                json!([tool("f")]),
                json!({"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [{"type": "function", "function": {"name": "secret"}}]}}),
            ),
            (
                json!([tool("f")]),
                json!({"type": "allowed_tools", "allowed_tools": {"mode": "secret", "tools": [{"type": "function", "function": {"name": "f"}}]}}),
            ),
            (
                json!([tool("f")]),
                json!({"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [{"type": "secret", "function": {"name": "f"}}]}}),
            ),
            (
                json!([tool("f")]),
                json!({"type": "allowed_tools", "allowed_tools": {"mode": "auto"}}),
            ),
        ] {
            let body = json!({"model": "m", "messages": [], "tools": tools, "tool_choice": choice});
            assert_eq!(
                refused(Route::ChatCompletions, &body.to_string()),
                "invalid_body",
                "{body}"
            );
        }
    }

    #[test]
    fn a_chat_request_llama_server_would_log_whole_as_it_refused_it_is_refused_first() {
        for (field, value) in [
            ("messages", r#"["secret"]"#),
            ("messages", r#"[{"content": "secret"}]"#),
            ("messages", r#"[{"role": 1, "content": "secret"}]"#),
            (
                "messages",
                r#"[{"role": "user", "content": {"text": "secret"}}]"#,
            ),
            (
                "messages",
                r#"[{"role": "user", "content": [{"text": "secret"}]}]"#,
            ),
            (
                "messages",
                r#"[{"role": "assistant", "tool_calls": [{"function": {"name": "f", "arguments": "secret"}}]}]"#,
            ),
            (
                "messages",
                r#"[{"role": "assistant", "tool_calls": [{"type": "code", "function": {"name": "f"}}]}]"#,
            ),
            (
                "messages",
                r#"[{"role": "assistant", "tool_calls": [{"type": "function", "function": {"arguments": "secret"}}]}]"#,
            ),
            (
                "messages",
                r#"[{"role": "assistant", "tool_calls": {"type": "function"}}]"#,
            ),
            ("messages", r#"{"role": "user", "content": "secret"}"#),
            ("tools", r#"{"name": "secret"}"#),
            (
                "tools",
                r#"[{"function": {"name": "f", "description": "secret"}}]"#,
            ),
            (
                "tools",
                r#"[{"type": "custom", "function": {"name": "f", "description": "secret"}}]"#,
            ),
            (
                "tools",
                r#"[{"type": "function", "function": {"description": "secret"}}]"#,
            ),
            (
                "tools",
                r#"[{"type": "function", "function": {"name": "f", "description": null}}]"#,
            ),
            (
                "tools",
                r#"[{"type": "function", "function": {"name": "f", "defer_loading": "secret"}}]"#,
            ),
            (
                "tools",
                r#"[{"type": "function", "defer_loading": 1, "function": {"name": "f"}}]"#,
            ),
            ("tool_choice", r#""secret""#),
            ("tool_choice", r#"{"type": "secret"}"#),
            ("tool_choice", "7"),
        ] {
            let body = format!(r#"{{"model": "m", "messages": [], "{field}": {value}}}"#).replacen(
                r#""messages": [], "messages""#,
                r#""messages""#,
                1,
            );
            assert_eq!(
                refused(Route::ChatCompletions, &body),
                "invalid_body",
                "{body}"
            );
        }
        let fine = json!({
            "model": "m",
            "messages": [
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": [{"type": "text", "text": "hi"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}}]},
                {"role": "assistant", "content": null, "tool_calls": [{"id": "1", "type": "function", "function": {"name": "f", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "1", "content": "42"},
            ],
            "tools": [{"type": "function", "function": {"name": "f", "description": "d", "parameters": {"type": "object"}}}],
            "tool_choice": "auto",
        });
        assert_eq!(refused(Route::ChatCompletions, &fine.to_string()), "");
        // Lemonade builds a Messages request's chat request anew, of a tool result's text.
        let anthropic = r#"{"model": "m", "max_tokens": 8, "messages": [{"role": "user", "content": [{"type": "tool_result", "content": "x"}]}]}"#;
        assert_eq!(refused(Route::Messages, anthropic), "");
    }

    #[test]
    fn a_messages_type_or_role_lemonade_would_log_as_it_ignored_it_is_refused() {
        let message = |content: Value| json!({"model": "m", "max_tokens": 8, "messages": [{"role": "user", "content": content}]});
        let fine = [
            message(json!("hi")),
            message(json!([
                {"type": "text", "text": "hi"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}},
                {"type": "document", "source": {"type": "text", "media_type": "text/plain", "data": "42"}},
                {"type": "tool_reference", "tool_name": "multiply"},
                {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERi0="}},
                {"type": "document", "source": {"type": "url", "url": "https://example.com/a.pdf"}},
                {"type": "document", "source": {"type": "content", "content": [{"type": "text", "text": "42"}]}},
                {"type": "tool_result", "tool_use_id": "1", "content": [{"type": "text", "text": "42"}, {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "AA=="}}]},
            ])),
            json!({"model": "m", "max_tokens": 8, "system": [{"type": "text", "text": "Be brief.", "cache_control": {"type": "ephemeral"}}], "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [{"type": "thinking", "thinking": "t", "signature": "s"}, {"type": "redacted_thinking", "data": "d"}, {"type": "tool_use", "id": "1", "name": "f", "input": {}}]},
            ]}),
            json!({"model": "m", "max_tokens": 8, "messages": [], "thinking": {"type": "enabled", "budget_tokens": 1024}}),
            json!({"model": "m", "max_tokens": 8, "messages": [], "container": "container_1"}),
            json!({"model": "m", "max_tokens": 8, "messages": [], "thinking": {"type": "adaptive"}}),
            json!({"model": "m", "max_tokens": 8, "messages": [], "thinking": {"type": "disabled"}, "output_config": {"format": {"type": "json_schema", "schema": {"type": "object"}}}}),
        ];
        for body in fine {
            assert_eq!(refused(Route::Messages, &body.to_string()), "", "{body}");
        }
        let refused_bodies = [
            message(json!([{"type": "secret"}])),
            message(json!([{"text": "hi"}])),
            message(
                json!([{"type": "tool_result", "tool_use_id": "1", "content": [{"type": "secret"}]}]),
            ),
            message(
                json!([{"type": "image", "source": {"type": "base64", "media_type": "secret", "data": "AA=="}}]),
            ),
            json!({"model": "m", "max_tokens": 8, "messages": [{"role": "secret", "content": "hi"}]}),
            json!({"model": "m", "max_tokens": 8, "messages": [], "system": [{"type": "secret"}]}),
            json!({"model": "m", "max_tokens": 8, "messages": [], "system": 7}),
            json!({"model": "m", "max_tokens": 8, "messages": [], "thinking": {"type": "secret"}}),
            json!({"model": "m", "max_tokens": 8, "messages": [], "output_config": {"format": {"type": "secret"}}}),
        ];
        for body in refused_bodies {
            assert_eq!(
                refused(Route::Messages, &body.to_string()),
                "invalid_body",
                "{body}"
            );
        }
    }

    #[test]
    fn a_messages_tool_choice_lemonade_or_llama_server_would_log_is_refused() {
        let tools = json!([{"name": "f", "input_schema": {"type": "object"}}, {"name": "g"}]);
        for choice in [
            json!({"type": "auto"}),
            json!({"type": "any"}),
            json!({"type": "none"}),
            json!({"type": "tool", "name": "f"}),
            json!({"type": "auto", "disable_parallel_tool_use": true}),
        ] {
            let body = json!({"model": "m", "max_tokens": 8, "messages": [], "tools": tools, "tool_choice": choice});
            assert_eq!(refused(Route::Messages, &body.to_string()), "", "{body}");
        }
        for (tools, choice) in [
            (tools.clone(), json!({"type": "secret"})),
            (tools.clone(), json!({"type": "tool", "name": "secret"})),
            (tools.clone(), json!({"type": "tool", "name": ""})),
            (tools.clone(), json!({"type": "tool"})),
            (json!(null), json!({"type": "tool", "name": "f"})),
            (
                json!([{"name": "f"}, {"name": "f"}]),
                json!({"type": "tool", "name": "f"}),
            ),
            (tools.clone(), json!("secret")),
            (tools.clone(), json!({"type": 7})),
        ] {
            let body = json!({"model": "m", "max_tokens": 8, "messages": [], "tools": tools, "tool_choice": choice});
            assert_eq!(
                refused(Route::Messages, &body.to_string()),
                "invalid_body",
                "{body}"
            );
        }
    }

    #[test]
    fn a_responses_request_llama_server_would_log_whole_as_it_refused_its_chat_request_is_refused_first()
     {
        for (field, value) in [
            ("tools", r#"["secret"]"#),
            // llama-server logs the type of a tool it skips, as the request gave it.
            ("tools", r#"[{"type": "secret"}]"#),
            ("tools", r#"[{"type": "web_search_preview"}]"#),
            (
                "tools",
                r#"[{"type": "function", "description": "secret"}]"#,
            ),
            (
                "tools",
                r#"[{"type": "function", "name": 1, "description": "secret"}]"#,
            ),
            (
                "tools",
                r#"[{"type": "function", "name": "f", "description": null, "parameters": "secret"}]"#,
            ),
            (
                "tools",
                r#"[{"type": "\u0066unction", "name": "f", "defer_loading": "secret"}]"#,
            ),
            ("tools", r#"{"type": "function", "name": "secret"}"#),
            ("tool_choice", r#""secret""#),
            ("tool_choice", r#"{"type": "secret"}"#),
            (
                "input",
                r#"[{"role": "user", "content": "hi", "tool_calls": [{"function": {"name": "f", "arguments": "secret"}}]}]"#,
            ),
            (
                "input",
                r#"[{"type": "message", "role": "assistant", "content": "hi", "tool_calls": "secret"}]"#,
            ),
            ("extra_params", r#"{"messages": [{"content": "secret"}]}"#),
            ("extra_params", r#"{"tools": [{"name": "secret"}]}"#),
            ("extra_params", r#"{"tool_choice": "secret"}"#),
            // llama-server names a chosen function the request doesn't supply once in its error.
            (
                "tool_choice",
                r#"{"type": "function", "function": {"name": "secret"}}"#,
            ),
            (
                "extra_params",
                r#"{"tool_choice": {"type": "function", "function": {"name": "secret"}}}"#,
            ),
            // It copies the tool choice on as it came, so it takes only the chat form.
            ("tool_choice", r#"{"type": "function", "name": "f"}"#),
        ] {
            let body = format!(r#"{{"model": "m", "input": "hi", "{field}": {value}}}"#).replacen(
                r#""input": "hi", "input""#,
                r#""input""#,
                1,
            );
            assert_eq!(refused(Route::Responses, &body), "invalid_body", "{body}");
        }
        let fine = json!({
            "model": "m",
            "input": [
                {"role": "developer", "content": "Be brief."},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "function_call", "call_id": "1", "name": "f", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "1", "output": "42"},
            ],
            "tools": [
                {"type": "function", "name": "f", "description": "d", "parameters": {"type": "object"}, "strict": true, "defer_loading": false},
            ],
            "tool_choice": {"type": "function", "function": {"name": "f"}},
            "extra_params": {"min_p": 0.1},
        });
        assert_eq!(refused(Route::Responses, &fine.to_string()), "");
        // extra_params' tools replace the request's own, for its tool choice too.
        let replaced = json!({
            "model": "m",
            "input": "hi",
            "tools": [{"type": "function", "name": "f"}],
            "tool_choice": {"type": "function", "function": {"name": "g"}},
            "extra_params": {"tools": [{"type": "function", "function": {"name": "g"}}]},
        });
        assert_eq!(refused(Route::Responses, &replaced.to_string()), "");
        for choice in [json!("auto"), json!("none"), json!("required")] {
            let body = json!({"model": "m", "input": "hi", "tool_choice": choice, "tools": null});
            assert_eq!(refused(Route::Responses, &body.to_string()), "", "{body}");
        }
    }

    #[test]
    fn a_body_of_many_small_values_takes_no_more_than_its_size_and_deep_nesting_is_refused() {
        let numbers = format!(r#"{{"model": "m", "stop": [{}0]}}"#, "0,".repeat(4 << 20));
        let checked = check(Route::ChatCompletions, numbers.as_bytes()).unwrap();
        assert!(matches!(&checked.body, Body::Json(fields) if fields.len() == 2));
        assert!(checked.body_for("user.engine").len() < numbers.len() + 64);
        let items = format!(
            r#"{{"model": "m", "input": [{}{{"role": "user"}}]}}"#,
            r#"{"role": "user"},"#.repeat(1 << 18)
        );
        assert_eq!(refused(Route::Responses, &items), "");
        let deep = format!(
            r#"{{"model": "m", "messages": {}{}}}"#,
            "[".repeat(10_000),
            "]".repeat(10_000)
        );
        assert_eq!(refused(Route::ChatCompletions, &deep), "nesting_too_deep");
    }

    #[test]
    fn an_answer_gives_back_the_model_as_the_client_named_it() {
        let answer = br#"{"model": "user.engine", "choices": [{"message": {"content": "42"}}]}"#;
        let given: Value =
            serde_json::from_str(&for_client(answer, "Qwen3-0.6B").unwrap().unwrap()).unwrap();
        assert_eq!(
            given,
            json!({"model": "Qwen3-0.6B", "choices": [{"message": {"content": "42"}}]})
        );
        assert_eq!(for_client(b"data: not json", "m"), Err(Unreadable));
    }

    #[test]
    fn each_streamed_event_names_only_the_model_the_client_asked_for_and_is_otherwise_as_it_came() {
        for (event, given) in [
            (
                r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"/var/lib/lemonade/.cache/huggingface/hub/models--unsloth--Qwen3-0.6B-GGUF/snapshots/1/Qwen3-0.6B-Q4_0.gguf","system_fingerprint":"b1-abc","choices":[{"index":0,"delta":{"content":"4"}}]}"#,
                r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"Qwen3-0.6B","system_fingerprint":"b1-abc","choices":[{"index":0,"delta":{"content":"4"}}]}"#,
            ),
            (
                r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"user.engine-finance","content":[],"usage":{"input_tokens":0}}}"#,
                r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"Qwen3-0.6B","content":[],"usage":{"input_tokens":0}}}"#,
            ),
            (
                r#"{"type":"response.completed","sequence_number":9,"response":{"id":"resp_1","object":"response","model":"user.engine-finance","output":[{"type":"message","content":[{"type":"output_text","text":"\"model\": 42"}]}]}}"#,
                r#"{"type":"response.completed","sequence_number":9,"response":{"id":"resp_1","object":"response","model":"Qwen3-0.6B","output":[{"type":"message","content":[{"type":"output_text","text":"\"model\": 42"}]}]}}"#,
            ),
            // Only the carried object is the answer's: what it carries in turn goes on as it came.
            (
                r#"{"type":"message_start","message":{"model":"user.engine-finance","message":{"model":"user.engine-finance"}}}"#,
                r#"{"type":"message_start","message":{"model":"Qwen3-0.6B","message":{"model":"user.engine-finance"}}}"#,
            ),
        ] {
            assert_eq!(
                for_client(event.as_bytes(), "Qwen3-0.6B"),
                Ok(Some(given.to_owned()))
            );
        }
        for event in [
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"model"}}"#,
            r#"{"type":"message_delta","message":"user.engine"}"#,
        ] {
            assert_eq!(
                for_client(event.as_bytes(), "Qwen3-0.6B"),
                Ok(None),
                "{event}"
            );
        }
    }

    /// llama-server's timings, as it adds them to an answer's last event or, with
    /// `timings_per_token`, to every event.
    const TIMINGS: &str = r#"{"cache_n":2092,"prompt_n":1,"prompt_ms":17.0,"prompt_per_token_ms":17.0,"prompt_per_second":58.8,"predicted_n":3,"predicted_ms":30.1,"predicted_per_token_ms":10.0,"predicted_per_second":99.7}"#;

    /// Lemonade's counts of an answer's prompt, as it adds them to a chat completion's last event.
    const CONTEXT: &str = r#"{"last_prompt_tokens":2093,"evaluated_prompt_tokens":1,"cached_prompt_tokens":2092,"uncached_prompt_tokens":1,"slot_id":0,"retained_context_tokens":2096,"capacity_tokens":8192}"#;

    #[test]
    fn no_answer_says_how_much_of_its_prompt_was_cached_or_how_long_it_took() {
        let progress = r#"{"total":2093,"cache":2092,"processed":2093,"time_ms":17}"#;
        for (shape, answer, given) in [
            (
                "chat completions",
                format!(
                    r#"{{"choices":[{{"index":0,"message":{{"role":"assistant","content":"hi"}}}}],"model":"user.engine","object":"chat.completion","usage":{{"completion_tokens":3,"prompt_tokens":2093,"total_tokens":2096,"prompt_tokens_details":{{"cached_tokens":2092}}}},"timings":{TIMINGS}}}"#
                ),
                r#"{"choices":[{"index":0,"message":{"role":"assistant","content":"hi"}}],"model":"Qwen3-0.6B","object":"chat.completion","usage":{"completion_tokens":3,"prompt_tokens":2093,"total_tokens":2096}}"#,
            ),
            (
                "chat completions' last chunk, with Lemonade's context counts",
                format!(
                    r#"{{"choices":[{{"index":0,"delta":{{}},"finish_reason":"stop"}}],"model":"user.engine","object":"chat.completion.chunk","timings":{TIMINGS},"x_lemonade_context":{CONTEXT}}}"#
                ),
                r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"model":"Qwen3-0.6B","object":"chat.completion.chunk"}"#,
            ),
            (
                "a chat completions chunk with progress",
                format!(
                    r#"{{"choices":[{{"index":0,"delta":{{"content":"h"}}}}],"model":"user.engine","object":"chat.completion.chunk","timings":{TIMINGS},"prompt_progress":{progress}}}"#
                ),
                r#"{"choices":[{"index":0,"delta":{"content":"h"}}],"model":"Qwen3-0.6B","object":"chat.completion.chunk"}"#,
            ),
            (
                "the Responses API",
                r#"{"id":"resp_1","model":"user.engine","object":"response","output":[],"status":"completed","usage":{"input_tokens":2093,"output_tokens":3,"total_tokens":2096,"input_tokens_details":{"cached_tokens":2092}}}"#.to_owned(),
                r#"{"id":"resp_1","model":"Qwen3-0.6B","object":"response","output":[],"status":"completed","usage":{"input_tokens":2093,"output_tokens":3,"total_tokens":2096}}"#,
            ),
            (
                "the Responses API's last event",
                format!(
                    r#"{{"type":"response.completed","response":{{"id":"resp_1","object":"response","status":"completed","model":"user.engine","output":[],"usage":{{"input_tokens":2093,"output_tokens":3,"total_tokens":2096,"input_tokens_details":{{"cached_tokens":2092}}}}}},"timings":{TIMINGS}}}"#
                ),
                r#"{"type":"response.completed","response":{"id":"resp_1","object":"response","status":"completed","model":"Qwen3-0.6B","output":[],"usage":{"input_tokens":2093,"output_tokens":3,"total_tokens":2096}}}"#,
            ),
            (
                "the Messages API",
                format!(
                    r#"{{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"user.engine","stop_reason":"end_turn","usage":{{"cache_read_input_tokens":2092,"input_tokens":1,"output_tokens":3}},"timings":{TIMINGS}}}"#
                ),
                r#"{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"Qwen3-0.6B","stop_reason":"end_turn","usage":{"input_tokens":2093,"output_tokens":3}}"#,
            ),
            (
                "the Messages API's first event",
                r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"user.engine","usage":{"cache_read_input_tokens":2092,"input_tokens":1,"output_tokens":0}}}"#.to_owned(),
                r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"Qwen3-0.6B","usage":{"input_tokens":2093,"output_tokens":0}}}"#,
            ),
            (
                "the Messages API's last delta",
                format!(
                    r#"{{"type":"message_delta","delta":{{"stop_reason":"end_turn"}},"usage":{{"output_tokens":3}},"timings":{TIMINGS}}}"#
                ),
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}"#,
            ),
        ] {
            assert_eq!(
                for_client(answer.as_bytes(), "Qwen3-0.6B")
                    .unwrap()
                    .as_deref(),
                Some(given),
                "{shape}"
            );
        }
        let text = r#"{"choices":[{"delta":{"content":"\"timings\": {\"cache_n\": 1}"}}]}"#;
        assert_eq!(
            for_client(text.as_bytes(), "m"),
            Ok(None),
            "content stays as it came"
        );
        for unread in [
            format!(r#"{{"model":"user.engine","choices":[],"timings":{TIMINGS},"timings":{{}}}}"#),
            r#"{"model":"user.engine","usage":{"prompt_tokens":3,"prompt_tokens_details":{"cached_tokens":2},"prompt_tokens":3}}"#
                .to_owned(),
            r#"{"type":"message_start","message":{"model":"x","model":"y","usage":{"cache_read_input_tokens":2}}}"#
                .to_owned(),
            format!(r#"[{{"timings":{TIMINGS}}}]"#),
        ] {
            assert_eq!(
                for_client(unread.as_bytes(), "m"),
                Err(Unreadable),
                "{unread}"
            );
        }
    }

    #[test]
    fn a_body_offers_tools_only_with_at_least_one() {
        for (body, tools) in [
            (
                r#"{"model": "m", "messages": [], "tools": [{"name": "ls"}]}"#,
                true,
            ),
            (r#"{"model": "m", "messages": [], "tools": [ ]}"#, false),
            (
                "{\"model\": \"m\", \"messages\": [], \"tools\": [\n\t\r ]}",
                false,
            ),
            (r#"{"model": "m", "messages": [], "tools": null}"#, false),
            (r#"{"model": "m", "messages": [], "tools": {}}"#, false),
            (r#"{"model": "m", "messages": []}"#, false),
        ] {
            assert_eq!(
                check(Route::Messages, body.as_bytes()).unwrap().tools,
                tools,
                "{body}"
            );
        }
        // Nearly the largest body the gateway reads, 16 MiB: 8 million elements, which a list of
        // their raw values would hold in 128 MiB, are counted, not kept, and refused.
        let zeros = vec!["0"; ((16 << 20) - 64) / 2].join(",");
        let body = format!(r#"{{"model": "m", "messages": [], "tools": [{zeros}]}}"#);
        let refusal = check(Route::Messages, body.as_bytes()).err().unwrap();
        assert!(
            refusal.message.contains("at most 10,000"),
            "{}",
            refusal.message
        );
    }

    #[test]
    fn a_field_the_gateway_doesnt_read_goes_on_raw_even_past_f64s_range() {
        let checked = check(Route::ChatCompletions, br#"{"model":"m","store":[5e2207]}"#).unwrap();
        assert_eq!(
            checked.body_for("user.engine"),
            br#"{"model":"user.engine","store":[5e2207]}"#
        );
    }

    #[test]
    fn usage_is_read_in_each_apis_names_and_nothing_else_of_the_answer() {
        let counts = |prompt, completion| Some(Usage { prompt, completion });
        for (answer, usage) in [
            (
                r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":7,"total_tokens":19}}"#,
                counts(Some(12), Some(7)),
            ),
            (
                r#"{"type":"response.completed","response":{"output":[],"usage":{"input_tokens":12,"output_tokens":7}}}"#,
                counts(Some(12), Some(7)),
            ),
            (
                r#"{"type":"message_start","message":{"content":[],"usage":{"input_tokens":12,"output_tokens":1}}}"#,
                counts(Some(12), Some(1)),
            ),
            (
                r#"{"type":"message_delta","delta":{},"usage":{"output_tokens":7}}"#,
                counts(None, Some(7)),
            ),
            (r#"{"choices":[{"delta":{"content":"\"usage\""}}]}"#, None),
            (r#"{"choices":[]}"#, None),
            ("[DONE]", None),
        ] {
            assert_eq!(super::usage(answer.as_bytes()), usage, "{answer}");
        }
        let mut stream = Usage::default();
        stream.update(counts(Some(12), Some(1)).unwrap());
        stream.update(counts(None, Some(7)).unwrap());
        assert_eq!(Some(stream), counts(Some(12), Some(7)));
    }

    #[test]
    fn an_engine_error_is_read_by_its_kind_in_each_apis_shape_and_nothing_else_is_one() {
        for (event, kind) in [
            (
                r#"{"error":{"code":503,"message":"server is shutting down","type":"unavailable_error"}}"#,
                Some("unavailable_error"),
            ),
            (
                r#"{"error":{"message":"llama-server was unresponsive","type":"api_error"},"type":"error"}"#,
                Some("api_error"),
            ),
            (
                r#"{"type":"error","code":"server_error","message":"failed"}"#,
                Some("server_error"),
            ),
            (
                r#"{"type":"response.failed","response":{"error":{"code":"server_error"}}}"#,
                Some("server_error"),
            ),
            (r#"{"error":{"message":"no kind"}}"#, Some("unknown")),
            (
                r#"{"type":"response.completed","response":{"error":null}}"#,
                None,
            ),
            (r#"{"error":null}"#, None),
            (r#"{"choices":[{"delta":{"content":"\"error\""}}]}"#, None),
            ("[DONE]", None),
        ] {
            assert_eq!(
                super::engine_error(event.as_bytes()).as_deref(),
                kind,
                "{event}"
            );
        }
    }

    #[test]
    fn only_an_event_with_generated_output_carries_it() {
        for (event, output) in [
            (
                r#"{"choices":[{"index":0,"delta":{"content":"The"}}]}"#,
                true,
            ),
            (
                r#"{"choices":[{"index":0,"delta":{"reasoning_content":"Hm"}}]}"#,
                true,
            ),
            (
                r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"name":"ls"}}]}}]}"#,
                true,
            ),
            (
                r#"{"type":"response.output_text.delta","delta":"The"}"#,
                true,
            ),
            (
                r#"{"type":"response.function_call_arguments.delta","delta":"{"}"#,
                true,
            ),
            (
                r#"{"type":"response.output_item.added","item":{"type":"function_call","name":"ls"}}"#,
                true,
            ),
            (
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{"}}"#,
                true,
            ),
            (
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"ls","input":{}}}"#,
                true,
            ),
            (
                r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":null}}]}"#,
                false,
            ),
            (r#"{"choices":[{"index":0,"delta":{"content":""}}]}"#, false),
            (r#"{"type":"response.output_text.delta","delta":""}"#, false),
            (
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":""}}"#,
                false,
            ),
            (r#"{"choices":[],"usage":{"prompt_tokens":5}}"#, false),
            (
                r#"{"type":"response.created","response":{"output":[]}}"#,
                false,
            ),
            (
                r#"{"type":"response.output_item.added","item":{"type":"message","content":[]}}"#,
                false,
            ),
            (
                r#"{"type":"message_start","message":{"content":[]}}"#,
                false,
            ),
            (
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
                false,
            ),
            (r#"{"type":"ping"}"#, false),
            ("[DONE]", false),
        ] {
            assert_eq!(carries_output(event.as_bytes()), output, "{event}");
        }
    }
}
