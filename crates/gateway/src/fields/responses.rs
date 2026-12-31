//! The Responses API's request shapes: input items and tools, and nothing that reaches a stored
//! response.

use std::collections::BTreeMap;
use std::fmt;

use http::StatusCode;
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::{Value, json};

use crate::fields::chat::{ChatToolCall, chat_tool_names, inline, not_inline, within_chat_shapes};
use crate::fields::{All, Entries, Entry, MAX_ENTRIES, Replaced, Shaped, object, top_level};
use crate::refusal::Refusal;

/// The functions a Responses request offered inside a namespace, as Codex offers an MCP server's
/// tools, by the flat name each reaches the engine under: an answer's calls go back as the client
/// named them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Namespaced(BTreeMap<String, (String, String)>);

impl Namespaced {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// What its names take in memory, each kept three ways in its entry.
    pub fn bytes(&self) -> usize {
        self.0
            .iter()
            .map(|(flat, (namespace, name))| {
                flat.capacity() + namespace.capacity() + name.capacity() + 3 * std::mem::size_of::<String>()
            })
            .sum()
    }

    /// The namespace and name of the function `flat` names, if it's one of a namespace's.
    pub fn of(&self, flat: &str) -> Option<(&str, &str)> {
        let (namespace, name) = self.0.get(flat)?;
        Some((namespace, name))
    }
}

pub(crate) const STATEFUL_FIELDS: [&str; 2] = ["previous_response_id", "conversation"];

/// Responses API input items that carry their content inline. An item without a type is a
/// message only if it has a role; otherwise, like `item_reference`, it names a stored item.
const INPUT_ITEM_TYPES: [&str; 4] = ["message", "function_call", "function_call_output", "reasoning"];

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

/// Items are read one at a time and dropped, so a long input isn't built.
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
                        serde_json::from_str::<All<ChatToolCall>>(calls.get()).is_ok_and(|all| all.0)
                    });
                    let media_inline = [item.content, item.output].iter().flatten().all(|parts| {
                        !parts.get().starts_with('[')
                            || serde_json::from_str::<All<Entry<ResponsesImage>>>(parts.get()).is_ok_and(|all| all.0)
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
/// the type as the request gave it. A namespace of such functions, as Codex sends an MCP server's
/// tools, reaches it as those functions, so its name goes in theirs.
#[derive(Deserialize)]
struct ResponsesTool<'a>(#[serde(borrow)] &'a RawValue);

impl ResponsesTool<'_> {
    fn shaped_as(&self, kinds: &[&str]) -> bool {
        let Ok(tool) = top_level(self.0.get().as_bytes()) else {
            return false;
        };
        let field = |name: &str| tool.iter().find(|(k, _)| k == name).map(|(_, v)| v.get());
        let text = |name: &str| field(name).and_then(|v| serde_json::from_str::<String>(v).ok());
        match text("type").as_deref() {
            Some("function") if kinds.contains(&"function") => {
                field("name").is_some_and(|name| name.starts_with('"'))
                    && field("description").is_none_or(|d| d.starts_with('"'))
                    && field("defer_loading").is_none_or(|d| matches!(d, "true" | "false"))
            }
            Some("namespace") if kinds.contains(&"namespace") => {
                text("name").is_some_and(|name| {
                    (1..=64).contains(&name.len())
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                }) && field("description").is_none_or(|d| d.starts_with('"'))
                    && field("tools")
                        .is_some_and(|tools| serde_json::from_str::<All<Function>>(tools).is_ok_and(|all| all.0))
            }
            _ => false,
        }
    }
}

impl Shaped for ResponsesTool<'_> {
    fn shaped(&self) -> bool {
        self.shaped_as(&["function", "namespace"])
    }
}

/// A namespace's tool, which is a function.
#[derive(Deserialize)]
struct Function<'a>(#[serde(borrow)] ResponsesTool<'a>);

impl Shaped for Function<'_> {
    fn shaped(&self) -> bool {
        self.0.shaped_as(&["function"])
    }
}

/// Each tool, and each function of a namespace in its place, named `<namespace>__<name>`; and
/// those names. None without a namespace. `tools` is shaped already.
fn flattened(tools: &str) -> Result<Option<(String, Namespaced)>, Refusal> {
    let refused = |message: String| Refusal::new(StatusCode::BAD_REQUEST, "invalid_body", message);
    let unread = || refused("tools is an array of tools".to_owned());
    let listed: Vec<&RawValue> = serde_json::from_str(tools).map_err(|_| unread())?;
    let mut read = Vec::with_capacity(listed.len());
    for tool in listed {
        let fields = top_level(tool.get().as_bytes())?;
        let text = |name: &str| {
            let raw = fields.iter().find(|(k, _)| k == name)?.1;
            serde_json::from_str::<String>(raw.get()).ok()
        };
        let (kind, name) = (text("type"), text("name").ok_or_else(unread)?);
        read.push((kind.as_deref() == Some("namespace"), name, tool, fields));
    }
    if !read.iter().any(|(namespace, ..)| *namespace) {
        return Ok(None);
    }
    // Counted before a namespace's tools are read into a list.
    let mut count = 0;
    for (namespace, _, _, fields) in &read {
        count += match (namespace, fields.iter().find(|(k, _)| k == "tools")) {
            (true, Some((_, inner))) => serde_json::from_str::<Entries>(inner.get()).map_err(|_| unread())?.0,
            _ => 1,
        };
    }
    if count > MAX_ENTRIES {
        return Err(refused(
            "tools holds at most 10,000 entries, a namespace's each".to_owned(),
        ));
    }
    let mut taken: std::collections::BTreeSet<String> = read
        .iter()
        .filter(|(namespace, ..)| !namespace)
        .map(|(_, name, ..)| name.clone())
        .collect();
    let (mut out, mut namespaced) = (Vec::new(), BTreeMap::new());
    for (namespace, name, tool, fields) in &read {
        if !namespace {
            out.push(tool.get().to_owned());
            continue;
        }
        let inner = fields.iter().find(|(k, _)| k == "tools").ok_or_else(unread)?.1;
        let functions: Vec<&RawValue> = serde_json::from_str(inner.get()).map_err(|_| unread())?;
        for function in functions {
            let function = top_level(function.get().as_bytes())?;
            let own = function
                .iter()
                .find(|(k, _)| k == "name")
                .and_then(|(_, v)| serde_json::from_str::<String>(v.get()).ok())
                .ok_or_else(unread)?;
            let flat = format!("{name}__{own}");
            if !taken.insert(flat.clone()) {
                return Err(refused(format!(
                    "namespace {name}'s tool {own} reaches the model as {flat}, a name another tool has"
                )));
            }
            let named = Value::String(flat.clone()).to_string();
            out.push(object(&function, &[("name", Some(named))]));
            namespaced.insert(flat, (name.clone(), own));
        }
    }
    Ok(Some((format!("[{}]", out.join(",")), Namespaced(namespaced))))
}

/// A chosen function in the Responses API's own form, `{"type": "function", "name"}`, or naming its
/// namespace there or in `function`, as the chat tool choice llama-server takes, of its flat name if
/// it has a namespace; `None` if it's a chat choice already.
fn chat_function(entry: &str) -> Option<String> {
    let fields = top_level(entry.as_bytes()).ok()?;
    let text = |fields: &[(String, &RawValue)], name: &str| {
        let raw = fields.iter().find(|(k, _)| k == name)?.1;
        serde_json::from_str::<String>(raw.get()).ok()
    };
    if text(&fields, "type")? != "function" {
        return None;
    }
    let function = fields
        .iter()
        .find(|(k, _)| k == "function")
        .and_then(|(_, v)| top_level(v.get().as_bytes()).ok());
    let (namespace, name) = match (function.as_deref(), text(&fields, "name")) {
        (_, Some(name)) => (text(&fields, "namespace"), name),
        (Some(function), None) => (Some(text(function, "namespace")?), text(function, "name")?),
        (None, None) => return None,
    };
    let name = namespace.map_or(name.clone(), |namespace| format!("{namespace}__{name}"));
    let named = json!({"name": name}).to_string();
    Some(object(
        &fields,
        &[("name", None), ("namespace", None), ("function", Some(named))],
    ))
}

/// A tool choice with each function it names in the Responses API's form, or by its namespace, as
/// `chat_function` makes it; `None` if it names none so.
fn flat_choice(choice: &str) -> Option<String> {
    if let Some(flat) = chat_function(choice) {
        return Some(flat);
    }
    let fields = top_level(choice.as_bytes()).ok()?;
    let allowed = fields.iter().find(|(k, _)| k == "allowed_tools")?.1;
    let allowed_fields = top_level(allowed.get().as_bytes()).ok()?;
    let tools = allowed_fields.iter().find(|(k, _)| k == "tools")?.1;
    let tools: Vec<&RawValue> = serde_json::from_str(tools.get()).ok()?;
    let flat: Vec<Option<String>> = tools.iter().map(|tool| chat_function(tool.get())).collect();
    if flat.iter().all(Option::is_none) {
        return None;
    }
    let tools: Vec<String> = flat
        .into_iter()
        .zip(&tools)
        .map(|(flat, tool)| flat.unwrap_or_else(|| tool.get().to_owned()))
        .collect();
    let allowed = object(&allowed_fields, &[("tools", Some(format!("[{}]", tools.join(","))))]);
    Some(object(&fields, &[("allowed_tools", Some(allowed))]))
}

/// Whether an input item is a function call naming a namespace, read without keeping the items.
struct NamespacedCalls(bool);

impl<'de> Deserialize<'de> for NamespacedCalls {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Call<'a> {
            #[serde(rename = "type", borrow)]
            kind: Option<&'a RawValue>,
            namespace: Option<IgnoredAny>,
        }
        struct Items;
        impl<'de> Visitor<'de> for Items {
            type Value = NamespacedCalls;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list of input items")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self::Value, A::Error> {
                let mut found = false;
                while let Some(call) = items.next_element::<Call<'de>>()? {
                    found |= call.namespace.is_some()
                        && call.kind.is_some_and(|kind| {
                            serde_json::from_str::<String>(kind.get()).is_ok_and(|kind| kind == "function_call")
                        });
                }
                Ok(NamespacedCalls(found))
            }
        }
        deserializer.deserialize_seq(Items)
    }
}

/// The input items, each function call of a namespace's function named as the engine knows it.
struct FlatInput(String);

impl<'de> Deserialize<'de> for FlatInput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Items;
        impl<'de> Visitor<'de> for Items {
            type Value = FlatInput;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list of input items")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self::Value, A::Error> {
                let mut out = String::from("[");
                while let Some(item) = items.next_element::<&'de RawValue>()? {
                    if out.len() > 1 {
                        out.push(',');
                    }
                    let fields = top_level(item.get().as_bytes())
                        .map_err(|_| serde::de::Error::custom("an input item isn't an object"))?;
                    let text = |name: &str| {
                        let raw = fields.iter().find(|(k, _)| k == name)?.1;
                        serde_json::from_str::<String>(raw.get()).ok()
                    };
                    match (text("type"), text("namespace"), text("name")) {
                        (Some(kind), Some(namespace), Some(name)) if kind == "function_call" => {
                            let flat = Value::String(format!("{namespace}__{name}")).to_string();
                            out.push_str(&object(&fields, &[("name", Some(flat)), ("namespace", None)]));
                        }
                        _ => out.push_str(item.get()),
                    }
                }
                out.push(']');
                Ok(FlatInput(out))
            }
        }
        deserializer.deserialize_seq(Items)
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

/// Refuses what llama-server would log whole as it refused the chat request it converts this to:
/// the tool choice goes on as it came, and `extra_params`' fields replace the converted request's.
/// Returns what goes to the engine in place of the request's tools and input, and the names it
/// gave a namespace's functions, if a tool is a namespace.
pub(crate) fn within_responses_shapes<'a>(
    fields: &[(String, &'a RawValue)],
    extra: &[(String, &'a RawValue)],
) -> Result<(Replaced, Namespaced), Refusal> {
    let tools_in = |fields: &[(String, &'a RawValue)]| fields.iter().find(|(k, _)| k == "tools").map(|(_, v)| v.get());
    // extra_params' tools replace those converted from the request's own.
    let mut supplied = match tools_in(extra) {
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
    let tools = tools_in(fields).filter(|tools| *tools != "null");
    if tools.is_some_and(|tools| !serde_json::from_str::<All<ResponsesTool>>(tools).is_ok_and(|all| all.0)) {
        return Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "tools is an array of tools, each of type function with a name of text, its description text, and defer_loading true or false, as llama-server reads them, or of type namespace with a name of at most 64 letters, digits, underscores, and hyphens, and tools of type function: it serves no other type",
        ));
    }
    let mut set = Vec::new();
    let namespaced = match tools.map(flattened).transpose()?.flatten() {
        Some(_) if tools_in(extra).is_some() => {
            return Err(Refusal::new(
                StatusCode::BAD_REQUEST,
                "invalid_body",
                "extra_params' tools replace the request's, so a namespace among the request's tools would go unserved",
            )
            .hint("send it without extra_params' tools"));
        }
        Some((tools, namespaced)) => {
            set.push(("tools", Some(tools)));
            supplied.extend(namespaced.0.keys().cloned());
            namespaced
        }
        None => Namespaced::default(),
    };
    // With the namespaces' flat names, which extra_params' tool choice may name too.
    within_chat_shapes(extra, &supplied)?;
    // A continuation offers what tools it likes, and its earlier calls of a namespace's functions
    // reach the engine flat all the same.
    let input = fields
        .iter()
        .find(|(k, v)| k == "input" && v.get().starts_with('['))
        .map(|(_, v)| v.get());
    if let Some(input) = input.filter(|input| serde_json::from_str::<NamespacedCalls>(input).is_ok_and(|calls| calls.0))
    {
        let FlatInput(input) = serde_json::from_str(input).map_err(|_| {
            Refusal::new(
                StatusCode::BAD_REQUEST,
                "invalid_body",
                "each input item is a JSON object",
            )
        })?;
        set.push(("input", Some(input)));
    }
    // The tool choice and response format go on as they came, but a choice of a namespace's
    // function by its namespace, which names it by its flat name.
    let choice = fields
        .iter()
        .find(|(k, _)| k == "tool_choice")
        .and_then(|(_, v)| flat_choice(v.get()));
    let flattened_choice = choice.as_deref().map(serde_json::from_str::<&RawValue>).transpose();
    let flattened_choice = flattened_choice
        .map_err(|_| Refusal::new(StatusCode::BAD_REQUEST, "invalid_body", "tool_choice is an object"))?;
    let copied: Vec<(String, &RawValue)> = fields
        .iter()
        .filter(|(k, _)| matches!(k.as_str(), "tool_choice" | "response_format"))
        .map(|(k, v)| {
            (
                k.clone(),
                if k == "tool_choice" {
                    flattened_choice.unwrap_or(v)
                } else {
                    v
                },
            )
        })
        .collect();
    within_chat_shapes(&copied, &supplied)?;
    set.extend(choice.map(|choice| ("tool_choice", Some(choice))));
    Ok((set, namespaced))
}

#[cfg(test)]
mod tests;
