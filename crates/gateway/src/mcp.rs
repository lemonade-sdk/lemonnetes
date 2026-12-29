//! `/mcp`: MCP's streamable HTTP, passed to agentgateway with the session's tags, which no client
//! sends, and each `tools/call` decided by control before it leaves.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use control::policy::{Label, TOOL_ANSWER_TIMEOUT};
use control::{KeyHash, Name, TAGS_HEADER, ToolCall, TraceId};
use http::header::{ACCEPT, CACHE_CONTROL, CONTENT_TYPE, ORIGIN, RETRY_AFTER};
use http::{HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

use crate::budget::holding;
use crate::refusal::Refusal;
use crate::routes::full;
use crate::stream::Passed;
use crate::{BoxError, Gateway, Infallible, fields};

/// The largest message: a tool call's arguments, such as code to run, are well below it.
const MAX_MESSAGE: usize = 1 << 20;

/// The methods a client may send. A response, to a request agentgateway sent, also passes.
/// Resources, prompts, completions, logging, and sampling stay out until a tool needs them.
const METHODS: [&str; 6] = [
    "initialize",
    "notifications/initialized",
    "ping",
    "tools/list",
    "tools/call",
    "notifications/cancelled",
];

/// List methods the gateway answers itself, each with its result's empty list: agentgateway
/// declares prompts and resources, which no tool serves, so MCP 2025-11-25 has them listed, empty.
const EMPTY_LISTS: [(&str, &str); 3] = [
    ("prompts/list", "prompts"),
    ("resources/list", "resources"),
    ("resources/templates/list", "resourceTemplates"),
];

/// The headers of MCP's transport that go on as they came, in each direction.
const SESSION: HeaderName = HeaderName::from_static("mcp-session-id");
const VERSION: HeaderName = HeaderName::from_static("mcp-protocol-version");

/// `tool` is as agentgateway lists it: its Tool's name, `_`, and the server's own.
#[derive(Debug, PartialEq)]
pub struct Message {
    pub id: Value,
    pub tool: Option<String>,
    pub empty: Option<&'static str>,
}

/// A JSON-RPC id, which is a string or a number: a client's id of any other shape is refused,
/// so a refusal's reply never builds what the client sent.
#[derive(Deserialize)]
#[serde(untagged)]
enum Id {
    Number(serde_json::Number),
    String(String),
}

/// A JSON-RPC message's top-level fields, read without building its params, result, or error.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    jsonrpc: Cow<'a, str>,
    #[serde(default)]
    id: Option<Id>,
    #[serde(default)]
    method: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    params: Option<&'a RawValue>,
    #[serde(default, borrow)]
    result: Option<&'a RawValue>,
    #[serde(default, borrow)]
    error: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Call<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
}

impl Message {
    /// The id as an audit line names it, unless it's longer than `LOGGED_ID`.
    pub fn logged_id(&self) -> Option<String> {
        match &self.id {
            Value::String(id) if id.len() > LOGGED_ID => None,
            // A string that reads as JSON is quoted, so `7` and `"7"` name two calls.
            Value::String(id) if serde_json::from_str::<Value>(id).is_ok() => {
                Some(Value::String(id.clone()).to_string())
            }
            Value::String(id) => Some(id.clone()),
            Value::Number(id) => Some(id.to_string()),
            _ => None,
        }
        .filter(|id| id.len() <= LOGGED_ID)
    }
}

fn invalid(message: &str) -> Refusal {
    Refusal::new(StatusCode::BAD_REQUEST, "invalid_message", message)
}

/// One JSON-RPC 2.0 message, never a batch: MCP's streamable HTTP has taken none since its
/// 2025-06-18 revision, and a batch would carry several calls past one decision.
pub fn check(body: &[u8]) -> Result<Message, (Refusal, Value)> {
    fields::within_depth(body).map_err(|refusal| (refusal, Value::Null))?;
    if body.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'[') {
        let refusal = Refusal::new(
            StatusCode::BAD_REQUEST,
            "batch_not_served",
            "send one JSON-RPC message per request: MCP takes no batches",
        );
        return Err((refusal, Value::Null));
    }
    let message: Envelope = serde_json::from_slice(body).map_err(|_| {
        (
            invalid("send one JSON-RPC message: a JSON object of jsonrpc, id, method, and params, or of a response's fields, each once"),
            Value::Null,
        )
    })?;
    let id = match &message.id {
        Some(Id::Number(n)) => Value::Number(n.clone()),
        Some(Id::String(s)) => Value::String(s.clone()),
        None => Value::Null,
    };
    let refused = |refusal: Refusal| (refusal, id.clone());
    if message.jsonrpc != "2.0" {
        return Err(refused(invalid("a message's jsonrpc is \"2.0\"")));
    }
    let Some(method) = message.method.as_deref() else {
        let answers = message.result.is_some() != message.error.is_some();
        return if answers && message.id.is_some() && message.params.is_none() {
            Ok(Message {
                id,
                tool: None,
                empty: None,
            })
        } else {
            Err(refused(invalid(
                "a message without a method is a response, with an id and a result or an error",
            )))
        };
    };
    let empty = EMPTY_LISTS
        .iter()
        .find(|(listed, _)| *listed == method)
        .map(|(_, list)| *list);
    if !METHODS.contains(&method) && empty.is_none() {
        return Err(refused(Refusal::new(
            StatusCode::BAD_REQUEST,
            "method_not_served",
            format!("the gateway passes {}", METHODS.join(", ")),
        )));
    }
    if message.result.is_some() || message.error.is_some() {
        return Err(refused(invalid("a request has no result or error")));
    }
    let tool = if method == "tools/call" {
        let call: Call = message
            .params
            .and_then(|p| serde_json::from_str(p.get()).ok())
            .ok_or_else(|| refused(invalid("tools/call names its tool in params.name")))?;
        Some(call.name.into_owned())
    } else {
        None
    };
    Ok(Message { id, tool, empty })
}

fn refused(status: StatusCode, refusal: &Refusal, id: &Value) -> Response<crate::Body> {
    let code = match refusal.code {
        "method_not_served" => -32601,
        _ if status == StatusCode::OK => -32602,
        _ if refusal.status.is_client_error() => -32600,
        _ => -32603,
    };
    let message = format!("{}: {}", refusal.code, refusal.message);
    let error = json!({"code": code, "message": message});
    // MCP's error for a message whose id isn't known has none; its ids are strings or numbers.
    let body = if id.is_null() {
        json!({"jsonrpc": "2.0", "error": error})
    } else {
        json!({"jsonrpc": "2.0", "id": id, "error": error})
    };
    let mut response = full(status, "application/json", body.to_string());
    // A JSON-RPC error sent as a 200 carries no Retry-After: only the 429s and 503s do.
    if matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
    ) && let Some(seconds) = refusal.retry_after()
    {
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(seconds));
    }
    // The requests counter and the audit read the refusal from here.
    response.extensions_mut().insert(refusal.clone());
    response
}

/// Tool calls one key may have running at once: one key can't hold every run the tools have.
const CALLS_PER_KEY: usize = 2;
/// How long an MCP session may go unused before the gateway forgets it: agentgateway's own.
const SESSION_IDLE: Duration = Duration::from_mins(30);
const MAX_SESSIONS: usize = 65_536;

/// The longest JSON-RPC id an audit line names; a client chooses it, so a longer one is left out.
const LOGGED_ID: usize = 64;
/// The most MCP sessions one key may have; past that, the gateway forgets that key's least
/// recently used, so one key can't push out everyone else's.
const SESSIONS_PER_KEY: usize = 16;

pub(crate) struct Tools {
    url: String,
    calls: Mutex<HashMap<KeyHash, Arc<Semaphore>>>,
    /// By the SHA-256 of the session's ID: its key, and when it was last used.
    sessions: Mutex<HashMap<KeyHash, (KeyHash, Instant)>>,
}

impl Tools {
    pub(crate) fn new(url: String) -> Self {
        Self {
            url,
            calls: Mutex::default(),
            sessions: Mutex::default(),
        }
    }

    fn admit(&self, key: &KeyHash) -> Option<OwnedSemaphorePermit> {
        let mut calls = self.calls.lock();
        calls.retain(|_, running| running.available_permits() < CALLS_PER_KEY);
        calls
            .entry(*key)
            .or_insert_with(|| Arc::new(Semaphore::new(CALLS_PER_KEY)))
            .clone()
            .try_acquire_owned()
            .ok()
    }

    fn owned(&self, id: &str, key: &KeyHash) -> Result<(), Refusal> {
        let mut sessions = self.sessions.lock();
        let id = KeyHash::of(id);
        if sessions
            .get(&id)
            .is_some_and(|(_, used)| used.elapsed() >= SESSION_IDLE)
        {
            sessions.remove(&id);
        }
        match sessions.get_mut(&id) {
            Some((owner, used)) if owner == key => {
                *used = Instant::now();
                Ok(())
            }
            Some(_) => Err(Refusal::new(
                StatusCode::FORBIDDEN,
                "session_of_another_key",
                "this MCP session was begun with another key; begin one of your own",
            )),
            // MCP's 404 tells a client to begin a new session.
            None => Err(Refusal::new(
                StatusCode::NOT_FOUND,
                "session_not_found",
                "the gateway doesn't know this MCP session; begin a new one",
            )),
        }
    }

    fn session(&self, headers: &http::HeaderMap, key: &KeyHash) -> Result<Option<String>, Refusal> {
        // No browser's client is served, so any Origin is one a DNS-rebinding page could send.
        if headers.contains_key(ORIGIN) {
            return Err(Refusal::new(
                StatusCode::FORBIDDEN,
                "origin_not_allowed",
                "the gateway serves no MCP client in a browser: send no Origin header",
            ));
        }
        let Some(id) = headers.get(SESSION) else {
            return Ok(None);
        };
        let id = id
            .to_str()
            .map_err(|_| invalid("an MCP session's ID is visible ASCII"))?;
        self.owned(id, key)?;
        Ok(Some(id.to_owned()))
    }

    fn began(&self, id: &str, key: &KeyHash) {
        let mut sessions = self.sessions.lock();
        sessions.retain(|_, (_, used)| used.elapsed() < SESSION_IDLE);
        let own: Vec<(KeyHash, Instant)> = sessions
            .iter()
            .filter(|(_, (owner, _))| owner == key)
            .map(|(id, (_, used))| (*id, *used))
            .collect();
        let oldest = if own.len() >= SESSIONS_PER_KEY {
            own.into_iter()
                .min_by_key(|(_, used)| *used)
                .map(|(id, _)| id)
        } else if sessions.len() >= MAX_SESSIONS {
            sessions
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(id, _)| *id)
        } else {
            None
        };
        if let Some(oldest) = oldest {
            sessions.remove(&oldest);
        }
        sessions.insert(KeyHash::of(id), (*key, Instant::now()));
    }

    fn ended(&self, id: &str) {
        self.sessions.lock().remove(&KeyHash::of(id));
    }
}

/// A message as it goes on: its body, its id, its tool call's admission, and its share of the
/// body budget, held until the body is sent.
type Taken = (
    BoxBody<Bytes, Infallible>,
    Value,
    Option<OwnedSemaphorePermit>,
);

impl Gateway {
    pub(super) async fn call_tools<B>(
        &self,
        key: KeyHash,
        trace_id: TraceId,
        user: &str,
        label: &Label,
        request: Request<B>,
    ) -> Response<crate::Body>
    where
        B: http_body::Body<Data = Bytes>,
        B::Error: Into<BoxError>,
    {
        let Some(tools) = &self.tools else {
            let refusal = Refusal::new(
                StatusCode::NOT_FOUND,
                "tools_not_enabled",
                "this install serves no tools",
            );
            return refused(refusal.status, &refusal, &Value::Null);
        };
        // A session's clearance can narrow after it began: listing tools is refused then too.
        if let Err(reply) = self.control.check_tools(&key, trace_id) {
            let mut refusal = Refusal::from(reply);
            if refusal.status == StatusCode::FORBIDDEN {
                refusal = Refusal::new(
                    refusal.status,
                    refusal.code,
                    "this key may not use the tools",
                )
                .audited();
            }
            return refused(refusal.status, &refusal, &Value::Null);
        }
        let method = request.method().clone();
        let session = match tools.session(request.headers(), &key) {
            Ok(session) => session,
            Err(refusal) => return refused(refusal.status, &refusal, &Value::Null),
        };
        let mut upstream = Request::builder().method(method.clone()).uri(&tools.url);
        for name in [ACCEPT, SESSION, VERSION] {
            if let Some(value) = request.headers().get(&name) {
                upstream = upstream.header(name, value);
            }
        }
        // An empty value would read as public, so tags that can't be sent refuse the request.
        let Ok(tags) = HeaderValue::from_str(&label.to_string()) else {
            let refusal = Refusal::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "the key's tags can't be sent to the tools",
            );
            return refused(refusal.status, &refusal, &Value::Null);
        };
        upstream = upstream.header(TAGS_HEADER, tags);
        let (body, id, held) = if method == Method::POST {
            upstream = upstream.header(CONTENT_TYPE, "application/json");
            let taken = self.message(&key, trace_id, user, tools, session.as_deref(), request);
            match taken.await {
                Ok(taken) => taken,
                Err(refusal) => return *refusal,
            }
        } else {
            (Full::new(Bytes::new()).boxed(), Value::Null, None)
        };
        let Ok(upstream) = upstream.body(body) else {
            let refusal = invalid("a header of the request isn't valid");
            return refused(refusal.status, &refusal, &id);
        };
        let unreachable = |code, message: &str| {
            tracing::warn!(code, "agentgateway didn't answer");
            let status = if code == "tools_timeout" {
                StatusCode::GATEWAY_TIMEOUT
            } else {
                StatusCode::BAD_GATEWAY
            };
            let refusal = Refusal::new(status, code, message).audited();
            refused(refusal.status, &refusal, &id)
        };
        let response =
            match tokio::time::timeout(TOOL_ANSWER_TIMEOUT, self.client.request(upstream)).await {
                Ok(Ok(response)) => response,
                Ok(Err(_)) => return unreachable("tools_unreachable", "the tools didn't answer"),
                Err(_) => return unreachable("tools_timeout", "the tools took too long"),
            };
        let (parts, incoming) = response.into_parts();
        // Without a session, agentgateway has no route: no tool yet. With one, MCP's 404 tells
        // the client its session ended, so it begins a new one.
        if parts.status == StatusCode::NOT_FOUND && session.is_none() {
            let refusal = Refusal::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "no_tools",
                "no tool is served yet; try again shortly",
            );
            return refused(refusal.status, &refusal, &id);
        }
        match (
            &session,
            parts.headers.get(SESSION).and_then(|v| v.to_str().ok()),
        ) {
            (None, Some(began)) => tools.began(began, &key),
            (Some(id), _) if method == Method::DELETE && parts.status.is_success() => {
                tools.ended(id);
            }
            _ => {}
        }
        let mut out = Response::new(Passed::new(incoming, TOOL_ANSWER_TIMEOUT, held, None).boxed());
        *out.status_mut() = parts.status;
        for name in [CONTENT_TYPE, CACHE_CONTROL, SESSION] {
            if let Some(value) = parts.headers.get(&name) {
                out.headers_mut().insert(name, value.clone());
            }
        }
        out
    }

    async fn message<B>(
        &self,
        key: &KeyHash,
        trace_id: TraceId,
        user: &str,
        tools: &Tools,
        session: Option<&str>,
        request: Request<B>,
    ) -> Result<Taken, Box<Response<crate::Body>>>
    where
        B: http_body::Body<Data = Bytes>,
        B::Error: Into<BoxError>,
    {
        let received = self
            .read(user, request, MAX_MESSAGE)
            .await
            .map_err(|refusal| Box::new(refused(refusal.status, &refusal, &Value::Null)))?;
        let message = check(&received.body)
            .map_err(|(refusal, id)| refused(refusal.status, &refusal, &id))?;
        if let Some(list) = message.empty {
            let body = json!({"jsonrpc": "2.0", "id": message.id, "result": {list: []}});
            return Err(Box::new(full(
                StatusCode::OK,
                "application/json",
                body.to_string(),
            )));
        }
        let size = received.body.len();
        let body = holding(received.body, received.budget, size);
        let Some(tool) = &message.tool else {
            return Ok((body, message.id, None));
        };
        let session = session.map(|id| String::from(KeyHash::of(id)));
        let request = message.logged_id();
        let call = ToolCall {
            mcp_session: session.as_deref(),
            request: request.as_deref(),
        };
        let (prefix, name) = tool.split_once('_').unwrap_or((tool, ""));
        let decided = Name::new(prefix)
            .map_err(|_| invalid("a tool's name is letters, digits, and punctuation"))
            .and_then(|prefix| {
                self.control
                    .check_tool(key, trace_id, &prefix, name, call)
                    .map_err(Refusal::from)
            });
        if let Err(refusal) = decided {
            // The message was taken, and its call refused, as a JSON-RPC error.
            let status = if refusal.status == StatusCode::FORBIDDEN {
                StatusCode::OK
            } else {
                refusal.status
            };
            return Err(Box::new(refused(status, &refusal, &message.id)));
        }
        let Some(held) = tools.admit(key) else {
            // A tool's own failure, as the code runner answers when it's busy: MCP clients throw
            // an HTTP error away as a transport failure, but show a model this.
            let why =
                format!("this key already runs {CALLS_PER_KEY} tool calls; try again shortly");
            let result = json!({
                "content": [{"type": "text", "text": json!({"error": why}).to_string()}],
                "structuredContent": {"error": why},
                "isError": true,
            });
            let body = json!({"jsonrpc": "2.0", "id": message.id, "result": result});
            let mut busy = full(StatusCode::OK, "application/json", body.to_string());
            let refusal =
                Refusal::new(StatusCode::TOO_MANY_REQUESTS, "too_many_tool_calls", why).audited();
            self.control
                .refused_tool_call(key, trace_id, call, refusal.code);
            busy.extensions_mut().insert(refusal);
            return Err(Box::new(busy));
        };
        Ok((body, message.id, Some(held)))
    }
}

#[cfg(test)]
mod tests;
