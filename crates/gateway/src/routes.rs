//! The routes the gateway serves, and how a request reaches its engine: the key decides, control
//! places the request, and the answer comes back carrying its label.

use std::collections::{BTreeSet, HashMap};
use std::convert::Infallible;
use std::sync::Arc;

use bytes::Bytes;
use control::crd::Class;
use control::{KeyHash, Name, TraceId};
use http::header::{ALLOW, AUTHORIZATION, CACHE_CONTROL, CONNECTION, CONTENT_TYPE, RETRY_AFTER, WWW_AUTHENTICATE};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::admit::Caller;
use crate::fields::Route;
use crate::metrics::{MODELS, TOOLS};
use crate::refusal::Refusal;
use crate::{Body, BoxError, Gateway};

#[derive(Clone, Copy)]
enum Served {
    Engine(Route),
    Models,
    /// Lemonade's health route, which its clients, as GAIA, read before anything else.
    Health,
    Tools,
}

const MODEL_PATH: &str = "/v1/models/";
/// `false` on a failure a retry would repeat: Anthropic's and `OpenAI`'s SDKs follow it before
/// the status, so they don't run a whole generation again.
pub(crate) const SHOULD_RETRY: &str = "x-should-retry";

fn served(method: &Method, path: &str, anthropic: bool, trace_id: TraceId) -> Result<Served, Box<Response<Body>>> {
    let found = Route::ALL
        .into_iter()
        .find(|route| route.path() == path)
        .map(Served::Engine)
        .or_else(|| match path {
            "/mcp" => Some(Served::Tools),
            "/v1/models" => Some(Served::Models),
            "/v1/health" => Some(Served::Health),
            _ => path
                .strip_prefix(MODEL_PATH)
                .filter(|id| !id.is_empty() && !id.contains('/'))
                .map(|_| Served::Models),
        });
    match found {
        Some(served @ (Served::Models | Served::Health)) if method == Method::GET => Ok(served),
        Some(served @ Served::Engine(_)) if method == Method::POST => Ok(served),
        Some(served @ Served::Tools) if [Method::POST, Method::DELETE].contains(method) => Ok(served),
        Some(served) => {
            let mut refusal = refused(
                &Refusal::new(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "method_not_allowed",
                    "this route doesn't take that method",
                ),
                anthropic,
                trace_id,
            );
            let allowed = match served {
                Served::Models | Served::Health => "GET",
                Served::Engine(_) => "POST",
                // GET would open MCP's stream for a server's own messages, which no tool sends yet.
                Served::Tools => "POST, DELETE",
            };
            refusal.headers_mut().insert(ALLOW, HeaderValue::from_static(allowed));
            Err(Box::new(refusal))
        }
        None => {
            let listed: Vec<&str> = Route::ALL.map(Route::path).into();
            Err(Box::new(refused(
                &Refusal::new(
                    StatusCode::NOT_FOUND,
                    "route_not_served",
                    format!(
                        "no such route: the gateway serves {}, /v1/models, /v1/models/{{id}}, /v1/health, and /mcp, and all but /v1/messages and /mcp also under /api",
                        listed.join(", ")
                    ),
                ),
                false,
                trace_id,
            )))
        }
    }
}

/// The key `headers` carry: a bearer token, or the x-api-key Anthropic's clients send unless given
/// one.
fn key(headers: &HeaderMap) -> Option<KeyHash> {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .and_then(|(scheme, token)| scheme.eq_ignore_ascii_case("bearer").then_some(token))
        .or_else(|| headers.get("x-api-key").and_then(|value| value.to_str().ok()))
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(KeyHash::of)
}

/// The class a request asks to be served as, no better than its key's, and in its answer the class
/// it was.
pub(crate) const CLASS: HeaderName = HeaderName::from_static("l8s-class");

/// The class a request with `headers` is served as: the one it asks for, or its key's `best` if it
/// asks for none or a better one.
fn class(headers: &HeaderMap, best: Class) -> Result<Class, Refusal> {
    let Some(asked) = headers.get(&CLASS) else {
        return Ok(best);
    };
    asked
        .to_str()
        .map_err(|e| e.to_string())
        .and_then(str::parse::<Class>)
        .map(|asked| asked.max(best))
        .map_err(|e| Refusal::new(StatusCode::BAD_REQUEST, "invalid_class", format!("l8s-class: {e}")))
}

pub(crate) fn full(status: StatusCode, content_type: &'static str, body: impl Into<Bytes>) -> Response<Body> {
    let mut response = Response::new(Full::new(body.into()).map_err(|never| match never {}).boxed());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    // RFC 9111 §3.5 keeps a shared cache off answers to `Authorization` only, not `x-api-key`.
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if status == StatusCode::UNAUTHORIZED {
        headers.insert(WWW_AUTHENTICATE, HeaderValue::from_static(r#"Bearer realm="l8s""#));
    }
    response
}

/// Anthropic's clients read the status by the error's type. A 429 or 503 says when to retry, so
/// clients' SDKs wait rather than give up after two quick tries.
fn refused(refusal: &Refusal, anthropic: bool, trace_id: TraceId) -> Response<Body> {
    let body = if anthropic {
        let kind = match refusal.status {
            StatusCode::UNAUTHORIZED => "authentication_error",
            StatusCode::FORBIDDEN => "permission_error",
            StatusCode::NOT_FOUND => "not_found_error",
            StatusCode::PAYLOAD_TOO_LARGE => "request_too_large",
            StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
            StatusCode::SERVICE_UNAVAILABLE => "overloaded_error",
            StatusCode::GATEWAY_TIMEOUT => "timeout_error",
            status if status.is_server_error() => "api_error",
            _ => "invalid_request_error",
        };
        let message = format!("{}: {}", refusal.code, refusal.message);
        let mut error = json!({"type": kind, "message": message});
        if let Some(hint) = refusal.hint
            && let Some(error) = error.as_object_mut()
        {
            error.insert("hint".to_owned(), json!(hint));
        }
        json!({
            "type": "error",
            "error": error,
            "request_id": trace_id.to_string(),
        })
    } else {
        let kind = match refusal.status {
            StatusCode::NOT_FOUND => "not_found_error",
            StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
            StatusCode::SERVICE_UNAVAILABLE => "service_unavailable_error",
            status if status.is_server_error() => "server_error",
            _ => "invalid_request_error",
        };
        let mut error = json!({"message": refusal.message, "type": kind, "param": refusal.param, "code": refusal.code});
        if let Some(hint) = refusal.hint
            && let Some(error) = error.as_object_mut()
        {
            error.insert("hint".to_owned(), json!(hint));
        }
        json!({"error": error})
    };
    let mut response = full(refusal.status, "application/json", body.to_string());
    if let Some(seconds) = refusal.retry_after() {
        response.headers_mut().insert(RETRY_AFTER, HeaderValue::from(seconds));
    }
    if matches!(
        refusal.code,
        "engine_answer_unreadable" | "engine_answer_truncated" | "engine_misconfigured"
    ) {
        response
            .headers_mut()
            .insert(SHOULD_RETRY, HeaderValue::from_static("false"));
    }
    response
}

/// `/livez` and nothing else, with no key, body, or control.
pub fn live<B>(request: &Request<B>) -> Response<Body> {
    if request.method() == Method::GET && request.uri().path() == "/livez" {
        full(StatusCode::OK, "text/plain", "ok")
    } else {
        full(StatusCode::NOT_FOUND, "text/plain", "not found")
    }
}

fn labeled(mut response: Response<Body>, label: &control::policy::Label) -> Response<Body> {
    if let Ok(value) = HeaderValue::from_str(&label_value(label)) {
        response.headers_mut().insert(LABEL_HEADER, value);
    }
    response
}

/// The data label every answer carries, in the `L8s-Label` header: version 1 of the schema in
/// the chart's `label.schema.json`, shaped like the MCP `_meta` data-label convention.
/// `confidentiality` lists the tags the answer was cleared at, in ascending order: only someone
/// cleared for every one of them may read it. An empty list is public data. `integrity` is always
/// `untrusted`, since model output can be steered by its input.
pub const LABEL_HEADER: &str = "l8s-label";

pub(crate) fn label_value(label: &control::policy::Label) -> String {
    let tags: Vec<&str> = label.tags().collect();
    json!({"version": 1, "confidentiality": tags, "integrity": "untrusted"}).to_string()
}

/// The request ID every answer carries, by the name `OpenAI`'s API gives it; on `/v1/messages`,
/// it's also in `request-id`, as Anthropic's API names it.
pub(crate) const REQUEST_ID: &str = "x-request-id";

impl Gateway {
    pub async fn handle<B>(self: Arc<Self>, request: Request<B>) -> Result<Response<Body>, Infallible>
    where
        B: http_body::Body<Data = Bytes>,
        B::Error: Into<BoxError>,
    {
        let trace_id = TraceId::random();
        let anthropic = request.uri().path() == "/v1/messages";
        let mut response = self.answer(request, trace_id).await?;
        if let Ok(id) = HeaderValue::try_from(trace_id.to_string()) {
            if anthropic {
                response.headers_mut().insert("request-id", id.clone());
            }
            response.headers_mut().insert(REQUEST_ID, id);
        }
        Ok(response)
    }

    async fn answer<B>(self: Arc<Self>, request: Request<B>, trace_id: TraceId) -> Result<Response<Body>, Infallible>
    where
        B: http_body::Body<Data = Bytes>,
        B::Error: Into<BoxError>,
    {
        let arrived = Instant::now();
        // Lemonade serves each of its /v1 routes under /api/v1 too, as its own clients call them,
        // but for /v1/messages.
        let path = request.uri().path();
        let path = path
            .strip_prefix("/api")
            .filter(|rest| rest.starts_with("/v1/") && *rest != "/v1/messages")
            .unwrap_or(path)
            .to_owned();
        let anthropic = path == "/v1/messages";
        // Answered before any key is checked, so a client without one can't keep the connection.
        if request.method() == Method::GET && path == "/readyz" {
            let mut response = match self.control.current() {
                Ok(()) => full(StatusCode::OK, "text/plain", "ok"),
                Err(_) => full(StatusCode::SERVICE_UNAVAILABLE, "text/plain", "not ready"),
            };
            response
                .headers_mut()
                .insert(CONNECTION, HeaderValue::from_static("close"));
            return Ok(response);
        }
        let served = match served(request.method(), &path, anthropic, trace_id) {
            Ok(served) => served,
            Err(mut refusal) => {
                refusal
                    .headers_mut()
                    .insert(CONNECTION, HeaderValue::from_static("close"));
                return Ok(*refusal);
            }
        };
        let key = key(request.headers());
        let name = match served {
            Served::Engine(route) => route.as_str(),
            // It lists the models, as /v1/models does.
            Served::Models | Served::Health => MODELS,
            Served::Tools => TOOLS,
        };
        // A caller without a valid key gets its refusal and loses the connection.
        let unauthenticated = |refusal: &Refusal| {
            self.metrics.request(name, "", refusal.code, refusal.status);
            let mut response = refused(refusal, anthropic, trace_id);
            response
                .headers_mut()
                .insert(CONNECTION, HeaderValue::from_static("close"));
            response
        };
        let Some(key) = key else {
            return Ok(unauthenticated(&Refusal::invalid_key()));
        };
        let (user, label, best) = match self.control.check_key(&key) {
            Ok(holder) => (holder.user, holder.label, holder.class),
            Err(reply) => return Ok(unauthenticated(&reply.into())),
        };
        let tags = label.to_string();
        let answered = match served {
            Served::Models => self
                .models(&key, trace_id, path.strip_prefix(MODEL_PATH))
                .inspect(|r| self.metrics.request(name, &tags, "ok", r.status())),
            Served::Health => self
                .health(&key, trace_id)
                .await
                .inspect(|r| self.metrics.request(name, &tags, "ok", r.status())),
            Served::Engine(route) => match class(request.headers(), best) {
                Ok(class) => {
                    let caller = Caller {
                        user: &user,
                        tags: &tags,
                        class,
                    };
                    self.forward(route, key, trace_id, caller, arrived, request).await
                }
                Err(refusal) => Err(refusal),
            },
            Served::Tools => {
                let response = self.call_tools(key, trace_id, &user, &label, request).await;
                let outcome = match response.extensions().get::<Refusal>() {
                    Some(refusal) => {
                        if !refusal.audited {
                            self.control.refused_before_open(&key, trace_id, refusal.code);
                        }
                        refusal.code
                    }
                    None if response.status().is_success() => "ok",
                    None => "tools_error",
                };
                self.metrics.request(name, &tags, outcome, response.status());
                Ok(response)
            }
        };
        let response = answered.unwrap_or_else(|refusal| {
            if !refusal.audited {
                self.control.refused_before_open(&key, trace_id, refusal.code);
            }
            self.metrics.request(name, &tags, refusal.code, refusal.status);
            refused(&refusal, anthropic, trace_id)
        });
        // Once the session is known, every answer carries its label, refusals included.
        Ok(labeled(response, &label))
    }

    /// Lemonade's health answer, cut to what its clients read: its status, the oldest version of
    /// the Lemonades still serving `key`, and as loaded, the models `key` may use whose every engine
    /// Lemonade confirmed loaded, by the names it uses, each with the smallest window and fewest
    /// parallel requests of those engines, which a request gets wherever it lands. Nothing of
    /// another label's models, or of their engines' checkpoints or arguments.
    async fn health(&self, key: &KeyHash, trace_id: TraceId) -> Result<Response<Body>, Refusal> {
        let engines = |model: &str| {
            let model = Name::new(model).ok();
            model
                .and_then(|model| self.control.ready_now(key, &model).ok())
                .unwrap_or_default()
        };
        let endpoints: BTreeSet<String> = (self.control.list_models(key, trace_id)?.models.iter())
            .flat_map(|model| engines(&model.name))
            .map(|engine| engine.endpoint)
            .collect();
        // At once, so one stalled Lemonade holds the answer for its own timeout, not each one's.
        let answers = endpoints.into_iter().map(|endpoint| async move {
            let health = self.ask(&endpoint, "/api/v1/health").await;
            (
                endpoint,
                health.and_then(|answer| serde_json::from_slice::<LemonadeHealth>(&answer).ok()),
            )
        });
        let asked: HashMap<String, LemonadeHealth> = futures::future::join_all(answers)
            .await
            .into_iter()
            .filter_map(|(endpoint, health)| Some((endpoint, health?)))
            .collect();
        // Read again once Lemonade answered, as an answer held to its end is: a key closed or
        // narrowed meanwhile is refused, and only the engines that still serve a model count.
        let now = self.control.list_models(key, trace_id)?;
        let mut versions = Vec::new();
        let mut loaded = Vec::new();
        for model in &now.models {
            let engines = engines(&model.name);
            versions.extend(
                engines
                    .iter()
                    .filter_map(|engine| asked.get(&engine.endpoint)?.version.clone()),
            );
            // Lemonade names a model it loaded with or without its `user.` prefix.
            let entries: Option<Vec<&Loaded>> = engines
                .iter()
                .map(|engine| {
                    let named =
                        |e: &&Loaded| e.model_name.strip_prefix("user.").unwrap_or(&e.model_name) == engine.deployment;
                    asked.get(&engine.endpoint)?.all_models_loaded.iter().find(named)
                })
                .collect();
            let Some(entries) = entries.filter(|entries| !entries.is_empty()) else {
                continue;
            };
            let requests = entries.iter().filter_map(|e| e.parallel.as_ref()?.requests).min();
            let Some(mut entry) = entries
                .into_iter()
                .min_by_key(|e| e.window().unwrap_or(u64::MAX))
                .cloned()
            else {
                continue;
            };
            if let Some(parallel) = entry.parallel.as_mut() {
                parallel.requests = requests;
            }
            // Its whole window, for a client that reads no other, is the one a request has.
            let window = entry.window();
            if let Some(options) = entry.recipe_options.as_mut() {
                options.ctx_size = window;
            }
            let mut entry = json!(entry);
            if let Some(fields) = entry.as_object_mut() {
                fields.insert("model_name".to_owned(), json!(model.name));
                fields.insert("id".to_owned(), json!(model.name));
            }
            loaded.push(entry);
        }
        let release =
            |version: &String| -> Vec<u64> { version.split('.').map(|part| part.parse().unwrap_or(0)).collect() };
        let version = versions
            .iter()
            .min_by_key(|version| release(version))
            .ok_or_else(Refusal::not_ready)?;
        let body = json!({"status": "ok", "version": version, "all_models_loaded": loaded});
        Ok(full(StatusCode::OK, "application/json", body.to_string()))
    }

    /// A model `key` may not use is refused the same as one that doesn't exist.
    fn models(&self, key: &KeyHash, trace_id: TraceId, one: Option<&str>) -> Result<Response<Body>, Refusal> {
        let list = self.control.list_models(key, trace_id)?;
        let mut data = list
            .models
            .iter()
            .filter(|m| one.is_none_or(|name| m.name == name))
            .map(|m| {
                let created = m.created.map_or(0, k8s_openapi::jiff::Timestamp::as_second);
                json!({"id": m.name, "object": "model", "created": created, "owned_by": "l8s"})
            });
        let body = match one {
            None => json!({"object": "list", "data": data.collect::<Vec<Value>>()}),
            Some(_) => data.next().ok_or_else(|| {
                Refusal::new(
                    StatusCode::NOT_FOUND,
                    "model_not_found",
                    "no model of that name serves this key",
                )
                .hint("use one that /v1/models lists")
            })?,
        };
        Ok(full(StatusCode::OK, "application/json", body.to_string()))
    }
}

/// What Lemonade's clients, as GAIA, read of its health answer; the rest stays out of the gateway's.
#[derive(Deserialize)]
struct LemonadeHealth {
    version: Option<String>,
    #[serde(default)]
    all_models_loaded: Vec<Loaded>,
}

/// A loaded model's kind, and the window and parallel requests its engine runs with.
#[derive(Clone, Deserialize, Serialize)]
struct Loaded {
    #[serde(skip_serializing)]
    model_name: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recipe: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recipe_options: Option<Window>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parallel: Option<Parallel>,
}

impl Loaded {
    /// The window one request gets: its share of the engine's, if Lemonade reports one.
    fn window(&self) -> Option<u64> {
        let share = self.parallel.as_ref().and_then(|p| p.context_tokens);
        share.or_else(|| self.recipe_options.as_ref()?.ctx_size)
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Window {
    #[serde(skip_serializing_if = "Option::is_none")]
    ctx_size: Option<u64>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Parallel {
    #[serde(skip_serializing_if = "Option::is_none")]
    requests: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kv: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    on_overflow: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_tokens: Option<u64>,
}

#[cfg(test)]
mod tests;
