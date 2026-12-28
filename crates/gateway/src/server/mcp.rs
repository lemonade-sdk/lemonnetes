//! `/mcp`: MCP's streamable HTTP, passed to agentgateway with the session's tags, which no client
//! sends. One JSON-RPC message per request, of the methods tools need, and each `tools/call`
//! decided by control before it leaves.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use control::{KeyHash, Name, TAGS_HEADER, ToolCall};
use http::header::{ACCEPT, CACHE_CONTROL, CONTENT_TYPE, RETRY_AFTER};
use http::{HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use parking_lot::Mutex;
use policy::{CallerKind, Label, TOOL_ANSWER_TIMEOUT};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

use super::{BoxError, Gateway, Passed, full};
use crate::fields;
use crate::refusal::Refusal;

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

/// A checked message: its id, for a refusal's reply, and the tool a `tools/call` names, as
/// agentgateway lists it: its Tool's name, `_`, and the server's own.
#[derive(Debug, PartialEq)]
pub struct Message {
    pub id: Value,
    pub tool: Option<String>,
    /// For a list the gateway answers itself, its result's empty list.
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

/// A `tools/call`'s tool name; its arguments are skipped unread.
#[derive(Deserialize)]
struct Call<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
}

fn invalid(message: &str) -> Refusal {
    Refusal::new(StatusCode::BAD_REQUEST, "invalid_message", message)
}

/// One JSON-RPC 2.0 message, never a batch: MCP's streamable HTTP has taken none since its
/// 2025-06-18 revision, and a batch would carry several calls past one decision. Only its
/// top-level fields and a call's tool name are read, so a body takes no more memory than itself.
/// A refusal comes with the message's id, if it had one.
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

/// A refusal as a JSON-RPC error, with `id` if the message had one.
fn refused(status: StatusCode, refusal: &Refusal, id: &Value) -> Response<super::Body> {
    let code = match refusal.code {
        "method_not_served" => -32601,
        _ if status == StatusCode::OK => -32602,
        _ if refusal.status.is_client_error() => -32600,
        _ => -32603,
    };
    let message = format!("{}: {}", refusal.code, refusal.message);
    let body = json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}});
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
/// The most MCP sessions the gateway remembers; past that, it forgets the least recently used.
const MAX_SESSIONS: usize = 65_536;
/// The most MCP sessions one key may have; past that, the gateway forgets that key's least
/// recently used, so one key can't push out everyone else's.
const SESSIONS_PER_KEY: usize = 16;

/// The longest JSON-RPC id an audit line names; a client chooses it, so a longer one is left out.
const LOGGED_ID: usize = 64;

/// What the gateway keeps for `/mcp`: agentgateway's URL, each key's running tool calls, and each
/// MCP session's key, so no other key uses the session.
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

    /// Room for one more of `key`'s tool calls, held until its answer ends.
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

    /// Whether `key` may use MCP session `id`: only one it began, still remembered.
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

    /// The MCP session `headers` name, if any, once it's shown to be `key`'s.
    fn session(&self, headers: &http::HeaderMap, key: &KeyHash) -> Result<Option<String>, Refusal> {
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

impl Gateway {
    /// Passes one request on `/mcp` to agentgateway, for `key`'s session at `label`, held by
    /// `user`.
    pub(super) async fn call_tools<B>(
        &self,
        key: KeyHash,
        user: &str,
        label: &Label,
        request: Request<B>,
    ) -> Response<super::Body>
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
        if let Err(reply) = self.control.check_tools(&key) {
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
        // Sessions don't record their caller's kind yet.
        upstream = upstream.header(CallerKind::HEADER, CallerKind::Unknown.as_str());
        let (body, id, held) = if method == Method::POST {
            let taken = self.message(&key, user, tools, session.as_deref(), request);
            match taken.await {
                Ok(taken) => taken,
                Err(refusal) => return *refusal,
            }
        } else {
            (Bytes::new(), Value::Null, None)
        };
        if !body.is_empty() {
            upstream = upstream.header(CONTENT_TYPE, "application/json");
        }
        let Ok(upstream) = upstream.body(Full::new(body).boxed()) else {
            let refusal = invalid("a header of the request isn't valid");
            return refused(refusal.status, &refusal, &id);
        };
        let unreachable = |code, message: &str| {
            tracing::warn!(code, "agentgateway didn't answer");
            let refusal = Refusal::new(StatusCode::BAD_GATEWAY, code, message).audited();
            refused(refusal.status, &refusal, &id)
        };
        let response =
            match tokio::time::timeout(TOOL_ANSWER_TIMEOUT, self.client.request(upstream)).await {
                Ok(Ok(response)) => response,
                Ok(Err(_)) => return unreachable("tools_unreachable", "the tools didn't answer"),
                Err(_) => {
                    return unreachable("tools_timeout", "the tools didn't answer in time");
                }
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

    /// Reads and checks one message for `key`, held by `user`, in the MCP session `session`, decides
    /// its tool call, if it's one, and admits it among `key`'s calls. Returns the body to send on,
    /// its id, and the call's admission.
    async fn message<B>(
        &self,
        key: &KeyHash,
        user: &str,
        tools: &Tools,
        session: Option<&str>,
        request: Request<B>,
    ) -> Result<(Bytes, Value, Option<OwnedSemaphorePermit>), Box<Response<super::Body>>>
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
        let Some(tool) = &message.tool else {
            return Ok((received.body, message.id, None));
        };
        let session = session.map(|id| String::from(KeyHash::of(id)));
        let request = match &message.id {
            Value::String(id) => Some(id.clone()),
            Value::Number(id) => Some(id.to_string()),
            _ => None,
        }
        .filter(|id| id.len() <= LOGGED_ID);
        let call = ToolCall {
            mcp_session: session.as_deref(),
            request: request.as_deref(),
        };
        let (prefix, name) = tool.split_once('_').unwrap_or((tool, ""));
        let decided = Name::new(prefix)
            .map_err(|_| invalid("a tool's name is letters, digits, and punctuation"))
            .and_then(|prefix| {
                self.control
                    .check_tool(key, &prefix, name, call)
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
            self.control.refused_tool_call(key, call, refusal.code);
            busy.extensions_mut().insert(refusal);
            return Err(Box::new(busy));
        };
        Ok((received.body, message.id, Some(held)))
    }
}

#[cfg(all(test, not(feature = "shuttle")))]
mod tests {
    use std::convert::Infallible;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};

    use control::crd::{Model, ModelDeployment, Session, SessionSpec, Tool, User, UserSpec};
    use control::{Control, DEFAULT_MAX_SESSION_LIFETIME, Stores};
    use http::header::{AUTHORIZATION, CONTENT_LENGTH};
    use http_body::Frame;
    use http_body_util::{Empty, StreamBody};
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use k8s_openapi::api::core::v1::Node;
    use k8s_openapi::api::discovery::v1::EndpointSlice;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
    use k8s_openapi::jiff::{SignedDuration, Timestamp};
    use kube::Resource;
    use kube::runtime::reflector;
    use kube::runtime::watcher;
    use tokio::time::Sleep;

    use super::*;
    use crate::label;

    const KEY: &str = "l8s-finance";
    const OTHER_KEY: &str = "l8s-finance-other";
    /// A key at `{finance, legal}`, above alice's clearance since it narrowed to finance.
    const NARROWED_KEY: &str = "l8s-finance-legal";

    /// Control with every cache listed; alice, cleared for finance, holding `KEY` and `OTHER_KEY` at
    /// `{finance}`, and `NARROWED_KEY` at `{finance, legal}`;
    /// tool `runner`, approved for finance, and `search`, which reaches the internet.
    fn control() -> Control {
        let meta = |name: &str| ObjectMeta {
            name: Some(name.to_owned()),
            namespace: Some("lemonade".to_owned()),
            uid: Some(format!("uid-{name}")),
            ..ObjectMeta::default()
        };
        let (users, mut users_writer) = reflector::store();
        let (sessions, mut sessions_writer) = reflector::store();
        let (tools, mut tools_writer) = reflector::store();
        let client =
            kube::Client::try_from(kube::Config::new("http://127.0.0.1:1".parse().unwrap()))
                .unwrap();
        let control = Control::new(
            Stores {
                users,
                sessions,
                models: reflector::store().0,
                deployments: reflector::store().0,
                nodes: reflector::store().0,
                endpoint_slices: reflector::store().0,
                tools,
            },
            kube::Api::namespaced(client, "lemonade"),
            "lemonade",
            DEFAULT_MAX_SESSION_LIFETIME,
        );
        let alice = User {
            metadata: meta("alice"),
            spec: UserSpec {
                clearance: vec!["finance".to_owned()],
            },
        };
        for (key, label) in [
            (KEY, &["finance"][..]),
            (OTHER_KEY, &["finance"][..]),
            (NARROWED_KEY, &["finance", "legal"][..]),
        ] {
            sessions_writer.apply_watcher_event(&watcher::Event::Apply(Session {
                metadata: ObjectMeta {
                    creation_timestamp: Some(Time(Timestamp::now())),
                    owner_references: alice.owner_ref(&()).map(|owner| vec![owner]),
                    ..meta(&String::from(KeyHash::of(key)))
                },
                spec: SessionSpec {
                    label: label.iter().map(|&t| t.to_owned()).collect(),
                    expires_at: Time(Timestamp::now() + SignedDuration::from_hours(1)),
                },
            }));
        }
        users_writer.apply_watcher_event(&watcher::Event::Apply(alice));
        for (name, internet) in [("runner", false), ("search", true)] {
            let tool: Tool = serde_json::from_value(json!({
                "metadata": meta(name),
                "spec": {
                    "server": {"service": {"name": name}, "port": 8080},
                    "capabilities": {"internet": internet},
                    "approvedFor": ["finance"],
                    "isolation": "perCall",
                    "tools": ["run"],
                    "descriptions": {"run": "Runs code."},
                    "inputSchemas": {"run": {"type": "object", "properties": {"code": {"type": "string"}}, "required": ["code"]}},
                },
            }))
            .unwrap();
            tools_writer.apply_watcher_event(&watcher::Event::Apply(tool));
        }
        control.observe::<User>(&Ok(watcher::Event::InitDone));
        control.observe::<Session>(&Ok(watcher::Event::InitDone));
        control.observe::<Model>(&Ok(watcher::Event::InitDone));
        control.observe::<ModelDeployment>(&Ok(watcher::Event::InitDone));
        control.observe::<Node>(&Ok(watcher::Event::InitDone));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        control.observe::<Tool>(&Ok(watcher::Event::InitDone));
        control
    }

    /// What agentgateway received: each request's method, headers, and body.
    type Received = Arc<Mutex<Vec<(Method, http::HeaderMap, Bytes)>>>;

    /// A gateway serving tools through a server that records each request and answers `status`
    /// with a session.
    async fn gateway(status: StatusCode) -> (Arc<Gateway>, Received) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let received = Received::default();
        tokio::spawn({
            let received = received.clone();
            async move {
                loop {
                    let (socket, _) = listener.accept().await.unwrap();
                    let received = received.clone();
                    let service = service_fn(move |request: Request<hyper::body::Incoming>| {
                        let received = received.clone();
                        async move {
                            let (parts, body) = request.into_parts();
                            let body = body.collect().await.unwrap().to_bytes();
                            received
                                .lock()
                                .unwrap()
                                .push((parts.method, parts.headers, body));
                            let mut answer = Response::new(Full::new(Bytes::from_static(
                                br#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
                            )));
                            *answer.status_mut() = status;
                            answer
                                .headers_mut()
                                .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                            answer
                                .headers_mut()
                                .insert(SESSION, HeaderValue::from_static("session-1"));
                            Ok::<_, Infallible>(answer)
                        }
                    });
                    tokio::spawn(
                        http1::Builder::new().serve_connection(TokioIo::new(socket), service),
                    );
                }
            }
        });
        let gateway = Gateway::new(
            control(),
            "lemonade-key".to_owned(),
            1 << 30,
            Duration::from_secs(60),
            4,
        )
        .with_tools(Some(url));
        (Arc::new(gateway), received)
    }

    /// A message from `key`, in MCP `session` if given, with label headers no client may set.
    fn post(key: &str, session: Option<&str>, body: &'static str) -> Request<Full<Bytes>> {
        let mut request = Request::post("/mcp")
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .header(ACCEPT, "application/json, text/event-stream")
            .header(TAGS_HEADER, "")
            .header(CallerKind::HEADER, "person")
            .header(
                label::HEADER,
                r#"{"version":1,"confidentiality":[],"integrity":"untrusted"}"#,
            );
        if let Some(session) = session {
            request = request.header(SESSION, session);
        }
        request
            .body(Full::new(Bytes::from_static(body.as_bytes())))
            .unwrap()
    }

    const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;

    async fn answer(response: Response<super::super::Body>) -> (StatusCode, Value) {
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn tags_that_are_no_header_value_are_refused_not_sent_as_public() {
        let (gateway, received) = gateway(StatusCode::OK).await;
        let response = gateway
            .call_tools(
                KeyHash::of(KEY),
                "uid-alice",
                &Label::new(["fin\nance"]),
                post(KEY, None, INITIALIZE),
            )
            .await;
        let (status, refused) = answer(response).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        let message = refused["error"]["message"].as_str().unwrap();
        assert!(message.starts_with("internal_error: "), "{message}");
        assert!(received.lock().unwrap().is_empty());
    }

    #[test]
    fn one_message_of_the_methods_tools_need_passes_and_a_call_names_its_tool() {
        let passes = [
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
                None,
            ),
            (
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                None,
            ),
            (r#"{"jsonrpc":"2.0","id":"a","result":{}}"#, None),
            (
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"runner_run","arguments":{}}}"#,
                Some("runner_run"),
            ),
            (
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bare"}}"#,
                Some("bare"),
            ),
        ];
        for (body, tool) in passes {
            assert_eq!(
                check(body.as_bytes()).map(|m| m.tool),
                Ok(tool.map(str::to_owned)),
                "{body}"
            );
        }
        let refused = [
            (
                r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,
                "batch_not_served",
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"resources/read"}"#,
                "method_not_served",
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"sampling/createMessage"}"#,
                "method_not_served",
            ),
            (r#"{"id":1,"method":"ping"}"#, "invalid_message"),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{}}"#,
                "invalid_message",
            ),
            (r#"{"jsonrpc":"2.0","result":{}}"#, "invalid_message"),
            ("not json", "invalid_message"),
            (
                r#"{"jsonrpc":"2.0","id":[1],"method":"ping"}"#,
                "invalid_message",
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"ping","extra":true}"#,
                "invalid_message",
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"tools/call"}"#,
                "invalid_message",
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"ping","result":{}}"#,
                "invalid_message",
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":7}}"#,
                "invalid_message",
            ),
        ];
        for (body, code) in refused {
            assert_eq!(check(body.as_bytes()).unwrap_err().0.code, code, "{body}");
        }
        let deep = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"runner_run","arguments":{{"code":{}{}}}}}}}"#,
            "[".repeat(65),
            "]".repeat(65)
        );
        assert_eq!(
            check(deep.as_bytes()).unwrap_err().0.code,
            "nesting_too_deep"
        );
        let unserved = br#"{"jsonrpc":"2.0","id":"r1","method":"prompts/get"}"#;
        assert_eq!(check(unserved).unwrap_err().1, json!("r1"));
        let zeros = format!("[{}0]", "0,".repeat(100_000));
        let call = format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"arguments":{{"code":{zeros}}},"name":"runner_run"}}}}"#
        );
        assert_eq!(
            check(call.as_bytes()).map(|m| m.tool),
            Ok(Some("runner_run".to_owned()))
        );
    }

    #[tokio::test]
    async fn a_call_goes_on_with_the_sessions_tags_and_none_of_the_clients_label_headers() {
        let (gateway, received) = gateway(StatusCode::OK).await;
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"runner_run","arguments":{"code":"print(1)"}}}"#;

        let begun = gateway
            .clone()
            .handle(post(KEY, None, INITIALIZE))
            .await
            .unwrap();
        assert_eq!(begun.headers()[SESSION], "session-1");
        let response = gateway
            .clone()
            .handle(post(KEY, Some("session-1"), body))
            .await
            .unwrap();
        let label: Value =
            serde_json::from_str(response.headers()[label::HEADER].to_str().unwrap()).unwrap();
        assert_eq!(label["confidentiality"], json!(["finance"]));
        assert_eq!(answer(response).await.0, StatusCode::OK);
        let received = received.lock().unwrap();
        let [_, (method, headers, sent)] = received.as_slice() else {
            panic!("{received:?}");
        };
        assert_eq!(*method, Method::POST);
        assert_eq!(sent, body.as_bytes());
        assert_eq!(
            headers.get_all(TAGS_HEADER).iter().collect::<Vec<_>>(),
            ["finance"]
        );
        assert_eq!(headers[SESSION], "session-1");
        assert_eq!(
            headers
                .get_all(CallerKind::HEADER)
                .iter()
                .collect::<Vec<_>>(),
            ["unknown"]
        );
        for absent in [AUTHORIZATION.as_str(), label::HEADER] {
            assert!(headers.get(absent).is_none(), "{absent}");
        }
    }

    #[tokio::test]
    async fn a_call_of_a_tool_the_session_may_not_use_is_answered_with_an_error_and_never_sent() {
        let (gateway, received) = gateway(StatusCode::OK).await;
        for (body, code) in [
            (
                r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"search_run"}}"#,
                "internet_tool_public_only",
            ),
            (
                r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"runner_export"}}"#,
                "unknown_tool",
            ),
            (
                r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"absent_tool"}}"#,
                "unknown_tool",
            ),
        ] {
            let response = gateway.clone().handle(post(KEY, None, body)).await.unwrap();
            assert!(response.headers().get(RETRY_AFTER).is_none(), "{code}");
            let (status, error) = answer(response).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(error["id"], 7);
            assert_eq!(error["error"]["code"], -32602);
            let message = error["error"]["message"].as_str().unwrap();
            assert!(message.starts_with(code), "{message}");
        }
        assert!(received.lock().unwrap().is_empty());
    }

    #[test]
    fn every_refusal_on_mcp_after_the_key_check_writes_one_audit_line_naming_its_code() {
        let logged = super::super::tests::Captured::default();
        let seen = logged.clone();
        let _logging = super::super::tests::log_json(move || seen.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut at = 0;
        runtime.block_on(async {
            let (gateway, _received) = gateway(StatusCode::OK).await;
            gateway
                .clone()
                .handle(post(KEY, None, INITIALIZE))
                .await
                .unwrap();
            let tools = gateway.tools.as_ref().unwrap();
            let _running = [
                tools.admit(&KeyHash::of(OTHER_KEY)).unwrap(),
                tools.admit(&KeyHash::of(OTHER_KEY)).unwrap(),
            ];
            let call = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"runner_run","arguments":{}}}"#;
            for (key, session, body, code) in [
                (
                    KEY,
                    None,
                    r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"search_run"}}"#,
                    "internet_tool_public_only",
                ),
                (
                    KEY,
                    None,
                    r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"absent_tool"}}"#,
                    "unknown_tool",
                ),
                (
                    KEY,
                    None,
                    r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,
                    "batch_not_served",
                ),
                (
                    KEY,
                    None,
                    r#"{"jsonrpc":"2.0","id":1,"method":"resources/read"}"#,
                    "method_not_served",
                ),
                (KEY, None, r#"{"id":1,"method":"ping"}"#, "invalid_message"),
                (KEY, Some("session-9"), INITIALIZE, "session_not_found"),
                (OTHER_KEY, Some("session-1"), INITIALIZE, "session_of_another_key"),
                (NARROWED_KEY, None, INITIALIZE, "label_exceeds_clearance"),
            ] {
                let response = gateway
                    .clone()
                    .handle(post(key, session, body))
                    .await
                    .unwrap();
                let message = answer(response).await.1["error"]["message"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                assert!(message.starts_with(code), "{message}");
                super::super::tests::forbade_once(&logged, &mut at, code);
            }
            let busy = gateway
                .clone()
                .handle(post(OTHER_KEY, None, call))
                .await
                .unwrap();
            assert_eq!(
                busy.extensions().get::<Refusal>().map(|r| r.code),
                Some("too_many_tool_calls")
            );
            super::super::tests::forbade_once(&logged, &mut at, "too_many_tool_calls");
        });
    }

    #[tokio::test(start_paused = true)]
    async fn a_persons_messages_share_their_16_reads_across_their_keys() {
        let (gateway, _received) = gateway(StatusCode::OK).await;
        let stalled = |key: &str| {
            Request::post("/mcp")
                .header(AUTHORIZATION, format!("Bearer {key}"))
                .header(ACCEPT, "application/json, text/event-stream")
                .header(CONTENT_LENGTH, 10)
                .body(StreamBody::new(futures::stream::pending::<
                    Result<Frame<Bytes>, Infallible>,
                >()))
                .unwrap()
        };
        let reading: Vec<_> = (0..16)
            .map(|_| tokio::spawn(gateway.clone().handle(stalled(KEY))))
            .collect();
        tokio::task::yield_now().await;
        let response = gateway.clone().handle(stalled(OTHER_KEY)).await.unwrap();
        assert_eq!(
            response.extensions().get::<Refusal>().map(|r| r.code),
            Some("user_bodies_busy"),
            "alice's other key reads past her 16"
        );
        for read in reading {
            read.abort();
        }
    }

    #[tokio::test]
    async fn a_session_is_its_keys_alone_until_it_ends_and_get_is_refused() {
        let (gateway, received) = gateway(StatusCode::OK).await;
        let ping = r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;
        let empty = |method: Method, key: &str| {
            Request::builder()
                .method(method)
                .uri("/mcp")
                .header(AUTHORIZATION, format!("Bearer {key}"))
                .header(SESSION, "session-1")
                .body(Empty::<Bytes>::new())
                .unwrap()
        };

        let unknown = gateway
            .clone()
            .handle(post(KEY, Some("session-1"), ping))
            .await
            .unwrap();
        assert_eq!(answer(unknown).await.0, StatusCode::NOT_FOUND);
        gateway
            .clone()
            .handle(post(KEY, None, INITIALIZE))
            .await
            .unwrap();
        let (status, error) = answer(
            gateway
                .clone()
                .handle(post(OTHER_KEY, Some("session-1"), ping))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("session_of_another_key")
        );
        let stolen_end = gateway
            .clone()
            .handle(empty(Method::DELETE, OTHER_KEY))
            .await
            .unwrap();
        assert_eq!(stolen_end.status(), StatusCode::FORBIDDEN);
        let own = gateway
            .clone()
            .handle(post(KEY, Some("session-1"), ping))
            .await
            .unwrap();
        assert_eq!(own.status(), StatusCode::OK);
        let get = gateway
            .clone()
            .handle(empty(Method::GET, KEY))
            .await
            .unwrap();
        assert_eq!(get.status(), StatusCode::METHOD_NOT_ALLOWED);
        let ended = gateway
            .clone()
            .handle(empty(Method::DELETE, KEY))
            .await
            .unwrap();
        assert_eq!(ended.status(), StatusCode::OK);
        let after = gateway
            .clone()
            .handle(post(KEY, Some("session-1"), ping))
            .await
            .unwrap();
        assert_eq!(after.status(), StatusCode::NOT_FOUND);
        let methods: Vec<Method> = received
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.0.clone())
            .collect();
        assert_eq!(methods, [Method::POST, Method::POST, Method::DELETE]);
    }

    #[tokio::test]
    async fn a_session_above_its_persons_clearance_now_lists_no_tools() {
        let (gateway, received) = gateway(StatusCode::OK).await;
        for body in [
            INITIALIZE,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        ] {
            let (status, error) = answer(
                gateway
                    .clone()
                    .handle(post(NARROWED_KEY, None, body))
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
            assert!(
                error["error"]["message"]
                    .as_str()
                    .unwrap()
                    .starts_with("label_exceeds_clearance: this key may not use the tools"),
                "{error}"
            );
        }
        assert!(
            received.lock().unwrap().is_empty(),
            "nothing reached the tools"
        );
    }

    #[tokio::test]
    async fn mcp_is_counted_as_its_own_route_and_never_as_a_models_first_output() {
        let (gateway, _) = gateway(StatusCode::OK).await;
        gateway
            .clone()
            .handle(post(KEY, None, INITIALIZE))
            .await
            .unwrap();
        let refused =
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"absent_tool"}}"#;
        gateway
            .clone()
            .handle(post(KEY, Some("session-1"), refused))
            .await
            .unwrap();
        let metrics = gateway
            .metrics(
                &Request::get("/metrics")
                    .body(Empty::<Bytes>::new())
                    .unwrap(),
                None,
            )
            .await;
        let text = metrics.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(text.to_vec()).unwrap();
        for sample in [
            r#"l8s_gateway_requests_total{route="mcp",tags="finance",outcome="ok"} 1"#,
            r#"l8s_gateway_requests_total{route="mcp",tags="finance",outcome="unknown_tool"} 1"#,
            r#"l8s_gateway_first_token_seconds_count{kind="agent"} 0"#,
            r#"l8s_gateway_first_token_seconds_count{kind="chat"} 0"#,
        ] {
            assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
        }
    }

    /// An answer's body that comes only after `delay`, as from a tool working quietly.
    struct Late {
        delay: Pin<Box<Sleep>>,
        sent: bool,
    }

    impl http_body::Body for Late {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            if self.sent {
                return Poll::Ready(None);
            }
            match self.delay.as_mut().poll(cx) {
                Poll::Ready(()) => {
                    self.sent = true;
                    Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(
                        b"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n",
                    )))))
                }
                Poll::Pending => Poll::Pending,
            }
        }
    }

    #[tokio::test]
    async fn a_tools_quiet_stream_outlasts_the_chat_idle_timeout() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let service = service_fn(|_: Request<hyper::body::Incoming>| async {
                let mut answer = Response::new(Late {
                    delay: Box::pin(tokio::time::sleep(Duration::from_millis(300))),
                    sent: false,
                });
                answer
                    .headers_mut()
                    .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
                answer
                    .headers_mut()
                    .insert(SESSION, HeaderValue::from_static("session-1"));
                Ok::<_, Infallible>(answer)
            });
            http1::Builder::new()
                .serve_connection(TokioIo::new(socket), service)
                .await
                .unwrap();
        });
        let gateway = Arc::new(
            Gateway::new(
                control(),
                "lemonade-key".to_owned(),
                1 << 30,
                Duration::from_millis(50),
                4,
            )
            .with_tools(Some(url)),
        );

        let response = gateway.handle(post(KEY, None, INITIALIZE)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(body.starts_with(b"data: "), "{body:?}");
    }

    #[test]
    fn a_call_and_its_refusal_for_the_keys_load_name_it_alike_and_never_its_session() {
        let logged = super::super::tests::Captured::default();
        let seen = logged.clone();
        let _logging = super::super::tests::log_json(move || seen.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let text = runtime.block_on(async {
            let (gateway, _received) = gateway(StatusCode::OK).await;
            gateway
                .clone()
                .handle(post(KEY, None, INITIALIZE))
                .await
                .unwrap();
            let tools = gateway.tools.as_ref().unwrap();
            let key = KeyHash::of(KEY);
            let _running = [tools.admit(&key).unwrap(), tools.admit(&key).unwrap()];
            let call = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"runner_run","arguments":{}}}"#;
            let long = r#"{"jsonrpc":"2.0","id":"12345678901234567890123456789012345678901234567890123456789012345","method":"tools/call","params":{"name":"runner_run","arguments":{}}}"#;
            for call in [call, long] {
                gateway
                    .clone()
                    .handle(post(KEY, Some("session-1"), call))
                    .await
                    .unwrap();
            }
            String::from_utf8(logged.0.lock().unwrap().clone()).unwrap()
        });
        let audited: Vec<Value> = text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["target"] == "audit")
            .map(|line| {
                let fields = &line["fields"];
                json!([
                    fields["l8s.action"],
                    fields["l8s.reason"],
                    fields["jsonrpc.request.id"],
                    fields["mcp.session.id"],
                ])
            })
            .collect();
        let session = String::from(KeyHash::of("session-1"));
        assert_eq!(
            audited.last_chunk::<4>(),
            Some(&[
                json!(["tool_call", null, "7", session]),
                json!(["request_refused", "too_many_tool_calls", "7", session]),
                json!(["tool_call", null, null, session]),
                json!(["request_refused", "too_many_tool_calls", null, session]),
            ]),
            "{text}"
        );
        assert!(!text.contains("session-1"), "{text}");
    }

    #[tokio::test]
    async fn a_call_past_the_keys_limit_is_a_tools_error_the_model_reads() {
        let (gateway, received) = gateway(StatusCode::OK).await;
        gateway
            .clone()
            .handle(post(KEY, None, INITIALIZE))
            .await
            .unwrap();
        let tools = gateway.tools.as_ref().unwrap();
        let key = KeyHash::of(KEY);
        let _running = [tools.admit(&key).unwrap(), tools.admit(&key).unwrap()];
        let call = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"runner_run","arguments":{}}}"#;

        let response = gateway
            .clone()
            .handle(post(KEY, Some("session-1"), call))
            .await
            .unwrap();
        assert_eq!(
            response.extensions().get::<Refusal>().map(|r| r.code),
            Some("too_many_tool_calls")
        );
        let (status, answer) = answer(response).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer["id"], 7);
        assert_eq!(answer["result"]["isError"], true);
        assert_eq!(
            answer["result"]["structuredContent"]["error"],
            "this key already runs 2 tool calls; try again shortly"
        );
        assert_eq!(
            received.lock().unwrap().len(),
            1,
            "only initialize reached the tools"
        );
    }

    #[tokio::test]
    async fn prompts_and_resources_are_listed_empty_by_the_gateway() {
        let (gateway, received) = gateway(StatusCode::OK).await;
        gateway
            .clone()
            .handle(post(KEY, None, INITIALIZE))
            .await
            .unwrap();
        for (body, list) in [
            (
                r#"{"jsonrpc":"2.0","id":3,"method":"prompts/list"}"#,
                "prompts",
            ),
            (
                r#"{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{}}"#,
                "resources",
            ),
            (
                r#"{"jsonrpc":"2.0","id":3,"method":"resources/templates/list"}"#,
                "resourceTemplates",
            ),
        ] {
            let (status, answer) = answer(
                gateway
                    .clone()
                    .handle(post(KEY, Some("session-1"), body))
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{answer}");
            assert_eq!(answer["id"], 3);
            assert_eq!(answer["result"], json!({list: []}));
        }
        assert_eq!(
            received.lock().unwrap().len(),
            1,
            "only initialize reached the tools"
        );
    }

    #[tokio::test]
    async fn no_route_yet_is_no_tool() {
        let (gateway, _) = gateway(StatusCode::NOT_FOUND).await;
        let response = gateway
            .clone()
            .handle(post(KEY, None, INITIALIZE))
            .await
            .unwrap();
        assert_eq!(
            response.headers().get(RETRY_AFTER).unwrap(),
            "5",
            "a no_tools refusal is one a client should retry"
        );
        let (status, error) = answer(response).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("no_tools")
        );
    }

    #[test]
    fn a_session_unused_for_its_idle_time_is_forgotten_when_next_used() {
        let tools = Tools::new(String::new());
        let key = KeyHash::of(KEY);
        tools.began("idle", &key);
        tools.began("fresh", &key);
        let idle = Instant::now().checked_sub(SESSION_IDLE).unwrap();
        tools
            .sessions
            .lock()
            .get_mut(&KeyHash::of("idle"))
            .unwrap()
            .1 = idle;

        let refused = tools.owned("idle", &key).unwrap_err();
        assert_eq!(
            (refused.status, refused.code),
            (StatusCode::NOT_FOUND, "session_not_found")
        );
        assert!(!tools.sessions.lock().contains_key(&KeyHash::of("idle")));
        assert!(tools.owned("fresh", &key).is_ok());
    }

    #[test]
    fn a_key_past_its_sessions_loses_its_own_oldest_and_no_one_elses() {
        let tools = Tools::new(String::new());
        let (key, other) = (KeyHash::of(KEY), KeyHash::of(OTHER_KEY));
        tools.began("other", &other);
        let now = Instant::now();
        for n in 0..SESSIONS_PER_KEY {
            let id = format!("own-{n}");
            tools.began(&id, &key);
            let used = now
                .checked_sub(Duration::from_secs(100 - n as u64))
                .unwrap();
            tools.sessions.lock().get_mut(&KeyHash::of(&id)).unwrap().1 = used;
        }
        let used = now.checked_sub(Duration::from_secs(1_000)).unwrap();
        tools
            .sessions
            .lock()
            .get_mut(&KeyHash::of("other"))
            .unwrap()
            .1 = used;

        tools.began("own-new", &key);
        assert!(tools.owned("own-0", &key).is_err(), "its own oldest goes");
        for n in 1..SESSIONS_PER_KEY {
            assert!(tools.owned(&format!("own-{n}"), &key).is_ok());
        }
        assert!(tools.owned("own-new", &key).is_ok());
        assert!(
            tools.owned("other", &other).is_ok(),
            "an older session of another key stays"
        );
    }

    #[test]
    fn a_key_runs_at_most_two_tool_calls_at_once() {
        let tools = Tools::new(String::new());
        let (key, other) = (KeyHash::of(KEY), KeyHash::of(OTHER_KEY));

        let first = tools.admit(&key).unwrap();
        let _second = tools.admit(&key).unwrap();
        assert!(tools.admit(&key).is_none());
        assert!(tools.admit(&other).is_some(), "another key has its own");
        drop(first);
        assert!(tools.admit(&key).is_some());
    }

    #[tokio::test]
    async fn without_tools_the_route_says_so() {
        let gateway = Arc::new(Gateway::new(
            control(),
            "lemonade-key".to_owned(),
            1 << 30,
            Duration::from_secs(60),
            4,
        ));
        let (status, error) = answer(
            gateway
                .handle(post(
                    KEY,
                    None,
                    r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("tools_not_enabled")
        );
    }
}
