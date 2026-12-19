//! The routes the gateway serves, and how a request reaches its engine: the key decides, control
//! places the request, and the answer comes back carrying its label.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use control::{Answer, Candidate, Control, ErrorCode, ErrorReply, KeyHash, Name, RequestOpened};
use http::header::{
    ACCEPT, ALLOW, AUTHORIZATION, CACHE_CONTROL, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE,
    RETRY_AFTER,
};
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode};
use http_body::Frame;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
#[cfg(not(all(test, feature = "shuttle")))]
use parking_lot::Mutex;
use policy::Denial;
use serde_json::{Value, json};
#[cfg(all(test, feature = "shuttle"))]
use shuttle_parking_lot::Mutex;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::{Instant, Sleep};

use crate::fields::{self, Route, Usage};
use crate::label;
use crate::metrics::{self, EngineLoad, MODELS, Metrics, Scrape, TOOLS};
use crate::refusal::Refusal;

pub mod mcp;
mod preload;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Body = BoxBody<Bytes, BoxError>;

/// The largest request body accepted: prompts are text, and long ones are still well below this.
pub const MAX_BODY: usize = 16 << 20;
/// The largest JSON answer, or line of a streamed one, read whole, to give back its `model` as the
/// client named it.
const MAX_ANSWER: usize = 8 << 20;
const BODY_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long an answer that isn't streamed may take to load, prefill, and generate, unless the chart
/// sets another: Lemonade sends its headers only once it's done.
pub const HEADERS_TIMEOUT: Duration = Duration::from_secs(600);
/// How long an admitted request waits for one of its engine's slots, unless the chart sets another:
/// long enough for a model's load and a long answer ahead of it.
pub const SLOT_WAIT: Duration = Duration::from_secs(300);
/// The most of an answer the gateway holds for a client reading slower than its engine writes, so
/// the engine's slot frees once the engine is done though its client isn't, on top of hyper's
/// buffer and the socket's.
const TAIL: usize = 256 << 10;
/// Room in a request's charge for what `fields::for_engine` adds once its engine is known:
/// `chat_template_kwargs` and a model card's five sampling numbers, under 300 bytes.
const THINKING_ROOM: usize = 512;
/// Room in a request's charge for its engine's name in Lemonade, `user.` and a Kubernetes name of
/// at most 253 bytes.
const NAME_ROOM: usize = 258;
/// How long a request waits for its engine to become ready, unless the chart sets another: through
/// the kubelet's delivery of a changed engine list, up to its 60 s sync, its pins, and a load.
pub const HOLD: Duration = Duration::from_secs(120);
/// How often a Messages API stream gets a ping while its engine is silent between events.
const PING_EVERY: Duration = Duration::from_secs(1);
const PING: &[u8] = b"event: ping\ndata: {\"type\": \"ping\"}\n\n";
/// Requests that may wait for an engine, beyond those it works on, until the queue by band.
const ENGINE_WAITING: usize = 32;
/// How far back an engine's longest wait for a slot reaches, as the dashboard's 5-minute lines do.
const LONGEST_WAIT_WINDOW: Duration = Duration::from_secs(300);
/// The most of the body budget one person holds, across all their keys: a quarter, so one
/// person's stalled bodies leave the rest to everyone else.
const USER_SHARE: u32 = 4;
/// Bodies one person may be reading at once, across all their keys.
const USER_READS: usize = 16;
/// The most of the body budget one label's requests waiting for a slot hold: a quarter, so a
/// queue behind one label's busy engines leaves the rest to the other labels.
const WAITING_SHARE: u32 = 4;
/// Sessions whose last engine the gateway keeps; past this, it forgets the least recently used.
const STICKY_SESSIONS: usize = 1024;
/// How long Lemonade gets to serve its metrics, within Prometheus's 10 s scrape timeout.
const LEMONADE_METRICS_TIMEOUT: Duration = Duration::from_secs(5);

/// What a path serves: an engine's route, which takes POST; the model list, or one model in it,
/// which take GET; or the tools, which take POST and DELETE.
#[derive(Clone, Copy)]
enum Served {
    Engine(Route),
    Models,
    Model,
    Tools,
}

/// Where one model of the model list is, by its name: `/v1/models/{id}`.
const MODEL_PATH: &str = "/v1/models/";

/// The paths the gateway serves.
const PATHS: [(&str, Served); 10] = [
    (
        "/v1/chat/completions",
        Served::Engine(Route::ChatCompletions),
    ),
    ("/v1/responses", Served::Engine(Route::Responses)),
    ("/v1/messages", Served::Engine(Route::Messages)),
    ("/v1/embeddings", Served::Engine(Route::Embeddings)),
    ("/v1/rerank", Served::Engine(Route::Rerank)),
    (
        "/v1/audio/transcriptions",
        Served::Engine(Route::Transcriptions),
    ),
    ("/v1/audio/speech", Served::Engine(Route::Speech)),
    (
        "/v1/images/generations",
        Served::Engine(Route::ImageGenerations),
    ),
    ("/mcp", Served::Tools),
    ("/v1/models", Served::Models),
];

/// What `path` serves to `method`, or the refusal that says which methods or paths it takes.
fn served(method: &Method, path: &str, anthropic: bool) -> Result<Served, Box<Response<Body>>> {
    let found = PATHS
        .iter()
        .find(|(served, _)| *served == path)
        .map(|(_, served)| served)
        .or_else(|| {
            path.strip_prefix(MODEL_PATH)
                .filter(|id| !id.is_empty() && !id.contains('/'))
                .map(|_| &Served::Model)
        });
    match found {
        Some(served @ (Served::Models | Served::Model)) if method == Method::GET => Ok(*served),
        Some(served @ Served::Engine(_)) if method == Method::POST => Ok(*served),
        Some(served @ Served::Tools) if [Method::POST, Method::DELETE].contains(method) => {
            Ok(*served)
        }
        Some(served) => {
            let mut refusal = refused(
                &Refusal::new(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "method_not_allowed",
                    "this route doesn't take that method",
                ),
                anthropic,
            );
            let allowed = match served {
                Served::Models | Served::Model => "GET",
                Served::Engine(_) => "POST",
                // GET would open MCP's stream for a server's own messages, which no tool sends yet.
                Served::Tools => "POST, DELETE",
            };
            refusal
                .headers_mut()
                .insert(ALLOW, HeaderValue::from_static(allowed));
            Err(Box::new(refusal))
        }
        None => {
            let listed: Vec<&str> = PATHS.iter().map(|(served, _)| *served).collect();
            Err(Box::new(refused(
                &Refusal::new(
                    StatusCode::NOT_FOUND,
                    "route_not_served",
                    format!(
                        "the gateway serves {}, and {MODEL_PATH}{{id}}, each /v1 route but /v1/messages also under /api/v1",
                        listed.join(", ")
                    ),
                ),
                false,
            )))
        }
    }
}

/// The key `headers` carry: a bearer token, or the x-api-key Anthropic's clients send unless given
/// one.
pub fn key(headers: &HeaderMap) -> Option<KeyHash> {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .or_else(|| {
            headers
                .get("x-api-key")
                .and_then(|value| value.to_str().ok())
        })
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(KeyHash::of)
}

/// The most body bytes a request with `headers` may send: its `Content-Length`, or `max` without
/// one. `None` if that length is malformed or past `max`.
pub fn body_limit(headers: &HeaderMap, max: usize) -> Option<usize> {
    match headers.get(CONTENT_LENGTH) {
        Some(value) => value
            .to_str()
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|n| *n <= max),
        None => Some(max),
    }
}

/// Told once how an engine's streamed answer ended.
type End = Box<dyn FnOnce(Ended) + Send + Sync>;

/// Whether a streamed answer was whole, the usage it reported, when its first output went on, and
/// the kind of error it reported, if any.
struct Ended {
    whole: bool,
    usage: Usage,
    first_output: Option<Instant>,
    error: Option<String>,
}

pub struct Gateway {
    control: Control,
    /// Lemonade's `api-key`, which the gateway sends Lemonade's engines; none in a release with no
    /// Lemonade.
    lemonade_key: Option<String>,
    /// Bytes of request bodies held at once, from before one is read until it's sent on: each
    /// takes twice its `Content-Length`, or `MAX_BODY`, while it's read and checked, then the
    /// size of the body sent on.
    body_budget: Arc<Semaphore>,
    body_budget_size: u32,
    /// By `User` UID.
    user_shares: Mutex<HashMap<String, UserShare>>,
    /// By label: the bytes its requests waiting for a slot hold.
    waiting_shares: Mutex<HashMap<String, Arc<Semaphore>>>,
    /// How long a streamed answer may be silent before it ends as not whole.
    idle_timeout: Duration,
    /// How long an answer that isn't streamed gets until its headers, and a Messages API stream
    /// gets of silence: Lemonade's converter drops its own heartbeats there, so a prefill sends
    /// nothing at all.
    headers_timeout: Duration,
    /// How long an admitted request waits for a slot.
    slot_wait: Duration,
    /// How long a request whose model has engines at its label, none ready, waits for one.
    hold: Duration,
    /// Requests each engine works on at once, unless its `ModelDeployment` sets its own: a Lemonade
    /// engine's llama-server's slots, which the chart sets.
    engine_parallel: usize,
    client: Client<HttpConnector, BoxBody<Bytes, Infallible>>,
    engines: Mutex<HashMap<String, Admission>>,
    waits: Mutex<HashMap<String, Waits>>,
    /// Each session's last engine, so its prompt cache stays warm.
    sticky: Mutex<Sticky>,
    /// Which engines Lemonade has loaded.
    loaded: Mutex<preload::Loaded>,
    metrics: Arc<Metrics>,
    /// agentgateway, if this install serves tools.
    tools: Option<mcp::Tools>,
}

/// Each session's last engine, with the order sessions last used theirs in, for forgetting the
/// least recently used without scanning on every request.
#[derive(Default)]
struct Sticky {
    /// By session: the engine, and the use that recorded it.
    engines: HashMap<String, (String, u64)>,
    /// Uses, oldest first; a use that a later one of its session replaced is skipped.
    uses: VecDeque<(String, u64)>,
    next: u64,
    /// By engine: how many sessions it's the last engine of.
    sessions: HashMap<String, usize>,
}

impl Sticky {
    fn engine(&self, session: &str) -> Option<&String> {
        self.engines.get(session).map(|(deployment, _)| deployment)
    }

    /// Records `deployment` as `session`'s engine, forgetting the least recently used sessions
    /// beyond `limit`.
    fn remember(&mut self, session: String, deployment: String, limit: usize) {
        let used = self.next;
        self.next += 1;
        *self.sessions.entry(deployment.clone()).or_default() += 1;
        if let Some((replaced, _)) = self.engines.insert(session.clone(), (deployment, used)) {
            self.leave(&replaced);
        }
        self.uses.push_back((session, used));
        while self.engines.len() > limit {
            let Some((oldest, at)) = self.uses.pop_front() else {
                break;
            };
            if self
                .engines
                .get(&oldest)
                .is_some_and(|(_, last)| *last == at)
                && let Some((deployment, _)) = self.engines.remove(&oldest)
            {
                self.leave(&deployment);
            }
        }
        // Replaced uses pile up while no session is forgotten; dropping them every `limit` uses
        // keeps the queue within twice the map.
        if self.uses.len() > 2 * limit {
            let engines = &self.engines;
            self.uses
                .retain(|(session, at)| engines.get(session).is_some_and(|(_, last)| last == at));
        }
    }

    /// Counts one session fewer on `deployment`.
    fn leave(&mut self, deployment: &str) {
        if let Some(sessions) = self.sessions.get_mut(deployment) {
            *sessions -= 1;
            if *sessions == 0 {
                self.sessions.remove(deployment);
            }
        }
    }
}

/// Admission to one engine: the first answers at once, the second those and the ones waiting, and
/// the engine's slots, which the second holds.
type Admission = (Arc<Semaphore>, Arc<Semaphore>, usize);

/// One engine's requests waiting for a slot now, and the waits that ended within
/// `LONGEST_WAIT_WINDOW`.
#[derive(Default)]
struct Waits {
    /// When each request waiting now began, with how many began then.
    waiting: BTreeMap<Instant, usize>,
    /// When each wait ended, and how long it was: each longer than every later one, so the first
    /// is the window's longest.
    ended: VecDeque<(Instant, Duration)>,
}

impl Waits {
    /// Ends the wait that `began`, at `now`.
    fn end(&mut self, began: Instant, now: Instant) {
        if let Some(count) = self.waiting.get_mut(&began) {
            *count -= 1;
            if *count == 0 {
                self.waiting.remove(&began);
            }
        }
        let waited = now - began;
        while self.ended.back().is_some_and(|(_, w)| *w <= waited) {
            self.ended.pop_back();
        }
        self.ended.push_back((now, waited));
        // Drops waits past the window, so an engine no one scrapes keeps few.
        self.longest(now);
    }

    /// The longest wait at `now`: the oldest request's still waiting, or one that ended within the
    /// window.
    fn longest(&mut self, now: Instant) -> Duration {
        while self
            .ended
            .front()
            .is_some_and(|(at, _)| now - *at > LONGEST_WAIT_WINDOW)
        {
            self.ended.pop_front();
        }
        let ended = self.ended.front().map_or(Duration::ZERO, |(_, w)| *w);
        let waiting = self
            .waiting
            .keys()
            .next()
            .map_or(Duration::ZERO, |began| now - *began);
        ended.max(waiting)
    }
}

/// A request's wait for a slot of `engine`, timed when it ends, however it ends: with a slot, at
/// the slot wait, or with its client gone.
struct Waiting<'a> {
    gateway: &'a Gateway,
    engine: &'a str,
    began: Instant,
}

impl<'a> Waiting<'a> {
    fn begin(gateway: &'a Gateway, engine: &'a str) -> Self {
        let began = Instant::now();
        *gateway
            .waits
            .lock()
            .entry(engine.to_owned())
            .or_default()
            .waiting
            .entry(began)
            .or_default() += 1;
        Self {
            gateway,
            engine,
            began,
        }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let now = Instant::now();
        if let Some(waits) = self.gateway.waits.lock().get_mut(self.engine) {
            waits.end(self.began, now);
        }
        self.gateway
            .metrics
            .engine_wait(self.engine, now - self.began);
    }
}

/// A person's share of the body budget, and their reads in flight.
type UserShare = (Arc<Semaphore>, Arc<Semaphore>);

/// How a request's wait for an engine's slot ended.
enum Waited {
    Slot(OwnedSemaphorePermit),
    /// The engine no longer serves the request's model at its key's label.
    Gone,
    /// The slot wait ran out.
    Full,
}

/// A request admitted to its engine: control's request, the engine as dispatch authorized it, the
/// request's place in the engine's admission, and its slot.
struct Dispatched {
    guard: Opened,
    engine: Candidate,
    place: OwnedSemaphorePermit,
    slot: OwnedSemaphorePermit,
}

/// An engine's place in its admission, and its slot.
type Held = (OwnedSemaphorePermit, OwnedSemaphorePermit);

/// Where a request's candidates left it.
enum Placed {
    /// No engine serves the request.
    Nowhere,
    /// Every engine that does admits no more.
    Busy,
    /// An engine, with the request's place in its admission, and its slots to wait for.
    Admitted {
        candidate: Box<Candidate>,
        place: OwnedSemaphorePermit,
        running: Arc<Semaphore>,
    },
}

/// A request body as read, with the shares of the byte budget, its person's and the gateway's, it
/// holds until it's sent.
struct Received {
    accept: Option<HeaderValue>,
    content_type: Option<HeaderValue>,
    budget: (OwnedSemaphorePermit, OwnedSemaphorePermit),
    body: Bytes,
}

/// A request control has opened. Dropped before `complete`, it fails: a request whose client
/// went away, or that the gateway gave up on, still ends once.
struct Opened {
    control: Control,
    key: KeyHash,
    request: u64,
    open: bool,
}

impl Opened {
    /// Ends the request as refused for `refusal`'s code, and gives back the refusal, audited.
    fn refuse(mut self, refusal: Refusal) -> Refusal {
        self.open = false;
        if let Err(reply) = self
            .control
            .refuse_request(&self.key, self.request, refusal.code)
        {
            tracing::debug!(code = ?reply.code, "a refused request was already ended");
        }
        refusal.audited()
    }

    /// Ends the request as failed, with the kind of `error` its engine reported, if it reported one.
    fn fail(mut self, error: Option<&str>) {
        self.open = false;
        if let Err(reply) = self.control.fail_request(&self.key, self.request, error) {
            tracing::debug!(code = ?reply.code, "a failed request was already ended");
        }
    }

    /// Ends the request, whose `answer` is sent or held, and refuses if its session may no longer
    /// use what it ran on.
    fn complete(mut self, answer: Answer) -> Result<(), Refusal> {
        self.open = false;
        self.control
            .complete_request(&self.key, self.request, answer)
            .map_err(Refusal::from)
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.open
            && let Err(reply) = self.control.fail_request(&self.key, self.request, None)
        {
            tracing::debug!(code = ?reply.code, "a failed request was already ended");
        }
    }
}

fn full(status: StatusCode, content_type: &'static str, body: impl Into<Bytes>) -> Response<Body> {
    let mut response = Response::new(
        Full::new(body.into())
            .map_err(|never| match never {})
            .boxed(),
    );
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

/// A refusal in the shape `OpenAI` clients parse, or Anthropic's on the Messages API, whose type
/// its clients read the status by and whose message carries the code. A 429 or 503 says when to
/// retry, so clients' SDKs wait rather than give up after two quick tries.
fn refused(refusal: &Refusal, anthropic: bool) -> Response<Body> {
    let body = if anthropic {
        let kind = match refusal.status {
            StatusCode::UNAUTHORIZED => "authentication_error",
            StatusCode::FORBIDDEN => "permission_error",
            StatusCode::NOT_FOUND => "not_found_error",
            StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
            StatusCode::SERVICE_UNAVAILABLE => "overloaded_error",
            status if status.is_server_error() => "api_error",
            _ => "invalid_request_error",
        };
        let message = format!("{}: {}", refusal.code, refusal.message);
        json!({"type": "error", "error": {"type": kind, "message": message}})
    } else {
        json!({"error": {"message": refusal.message, "type": "l8s", "code": refusal.code}})
    };
    let mut response = full(refusal.status, "application/json", body.to_string());
    if let Some(seconds) = refusal.retry_after() {
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(seconds));
    }
    response
}

/// The answer to kubelet's liveness probe, on the health port: `/livez` and nothing else, with no
/// key, body, or control.
pub fn live<B>(request: &Request<B>) -> Response<Body> {
    if request.method() == Method::GET && request.uri().path() == "/livez" {
        full(StatusCode::OK, "text/plain", "ok")
    } else {
        full(StatusCode::NOT_FOUND, "text/plain", "not found")
    }
}

fn labeled(mut response: Response<Body>, label: &policy::Label) -> Response<Body> {
    if let Ok(value) = HeaderValue::from_str(&label::header_value(label)) {
        response.headers_mut().insert(label::HEADER, value);
    }
    response
}

impl Gateway {
    pub fn new(
        control: Control,
        lemonade_key: Option<String>,
        body_budget: u32,
        idle_timeout: Duration,
        engine_parallel: usize,
    ) -> Self {
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(CONNECT_TIMEOUT));
        connector.set_nodelay(true);
        Self {
            control,
            lemonade_key,
            body_budget: Arc::new(Semaphore::new(body_budget as usize)),
            body_budget_size: body_budget,
            user_shares: Mutex::default(),
            waiting_shares: Mutex::default(),
            idle_timeout,
            headers_timeout: HEADERS_TIMEOUT,
            slot_wait: SLOT_WAIT,
            hold: HOLD,
            engine_parallel,
            // Lemonade closes a connection after a streamed answer though it says keep-alive, so a
            // reused one can fail a request already sent.
            client: Client::builder(TokioExecutor::new())
                .pool_max_idle_per_host(0)
                .build(connector),
            engines: Mutex::default(),
            waits: Mutex::default(),
            sticky: Mutex::default(),
            loaded: Mutex::default(),
            metrics: Arc::default(),
            tools: None,
        }
    }

    /// Gives an answer that isn't streamed `headers_timeout` until its headers, and an admitted
    /// request `slot_wait` for a slot.
    #[must_use]
    pub fn with_waits(mut self, headers_timeout: Duration, slot_wait: Duration) -> Self {
        self.headers_timeout = headers_timeout;
        self.slot_wait = slot_wait;
        self
    }

    /// Holds a request whose engines are all unready for up to `hold`, until one is ready.
    #[must_use]
    pub fn with_hold(mut self, hold: Duration) -> Self {
        self.hold = hold;
        self
    }

    /// Serves `/mcp` through agentgateway at `url`, if there is one.
    #[must_use]
    pub fn with_tools(mut self, url: Option<String>) -> Self {
        self.tools = url.map(mcp::Tools::new);
        self
    }

    /// The session's last engine while it has a free slot, since it holds the session's prompt
    /// cache, or while no engine has one and it admits more; otherwise the one with the most free
    /// slots, then the most free waiting places, then the fewest sessions whose last engine it is,
    /// so sessions that start one at a time spread across idle engines, then one already loaded,
    /// then the first by name.
    fn choose(&self, session: &str, candidates: &[Candidate]) -> Option<Candidate> {
        let (stuck, sessions): (_, HashMap<&str, usize>) = {
            let sticky = self.sticky.lock();
            (
                sticky.engine(session).cloned(),
                candidates
                    .iter()
                    .filter_map(|c| {
                        Some((c.deployment.as_str(), *sticky.sessions.get(&c.deployment)?))
                    })
                    .collect(),
            )
        };
        let loaded: HashSet<&str> = {
            let loaded = self.loaded.lock();
            candidates
                .iter()
                .filter(|c| c.replica || loaded.engines.contains(&c.deployment))
                .map(|c| c.deployment.as_str())
                .collect()
        };
        let engines = self.engines.lock();
        let room = |candidate: &Candidate| {
            engines.get(&candidate.deployment).map_or_else(
                || {
                    let slots = candidate.slots.unwrap_or(self.engine_parallel);
                    (slots, slots + ENGINE_WAITING)
                },
                |(admitted, running, _)| {
                    (running.available_permits(), admitted.available_permits())
                },
            )
        };
        let none_free = candidates.iter().all(|c| room(c).0 == 0);
        candidates
            .iter()
            .find(|c| {
                let (free, places) = room(c);
                Some(&c.deployment) == stuck.as_ref() && places > 0 && (free > 0 || none_free)
            })
            .or_else(|| {
                candidates.iter().max_by(|a, b| {
                    room(a)
                        .cmp(&room(b))
                        .then_with(|| {
                            let held = sessions.get(a.deployment.as_str()).unwrap_or(&0);
                            sessions.get(b.deployment.as_str()).unwrap_or(&0).cmp(held)
                        })
                        .then_with(|| {
                            let warm = |c: &Candidate| loaded.contains(c.deployment.as_str());
                            warm(a).cmp(&warm(b))
                        })
                        .then_with(|| b.deployment.cmp(&a.deployment))
                })
            })
            .cloned()
    }

    /// The engine `choose` picks for `session`, with a place in its admission taken; if another
    /// request took that engine's last place in the meantime, the next choice among the rest.
    fn admit(&self, session: &str, candidates: &[Candidate]) -> Placed {
        if candidates.is_empty() {
            return Placed::Nowhere;
        }
        let mut left = candidates.to_vec();
        while let Some(candidate) = self.choose(session, &left) {
            let (admitted, running, _) = self
                .engines
                .lock()
                .entry(candidate.deployment.clone())
                .or_insert_with(|| {
                    let slots = candidate.slots.unwrap_or(self.engine_parallel);
                    (
                        Arc::new(Semaphore::new(slots + ENGINE_WAITING)),
                        Arc::new(Semaphore::new(slots)),
                        slots,
                    )
                })
                .clone();
            if let Ok(place) = admitted.try_acquire_owned() {
                return Placed::Admitted {
                    candidate: Box::new(candidate),
                    place,
                    running,
                };
            }
            left.retain(|c| c.deployment != candidate.deployment);
        }
        Placed::Busy
    }

    fn remember(&self, session: String, deployment: String) {
        self.sticky
            .lock()
            .remember(session, deployment, STICKY_SESSIONS);
    }

    /// Room for `bytes` in the share of the byte budget that requests at `tags` waiting for a
    /// slot hold, if it has that much left.
    fn waiting_room(&self, tags: &str, bytes: usize) -> Option<OwnedSemaphorePermit> {
        let size = (self.body_budget_size / WAITING_SHARE).max(1);
        let share = {
            let mut shares = self.waiting_shares.lock();
            shares.retain(|_, share| Arc::strong_count(share) > 1);
            Arc::clone(
                shares
                    .entry(tags.to_owned())
                    .or_insert_with(|| Arc::new(Semaphore::new(size as usize))),
            )
        };
        share
            .try_acquire_many_owned(u32::try_from(bytes).unwrap_or(u32::MAX).min(size))
            .ok()
    }

    /// The answer on the metrics port, with no key: the gateway's own metrics at `GET /metrics`,
    /// with when its served certificate `certificate_expires`, Lemonade's at
    /// `GET /metrics/lemonade`, and nothing else.
    pub async fn metrics<B>(
        &self,
        request: &Request<B>,
        certificate_expires: Option<u64>,
    ) -> Response<Body> {
        match (request.method(), request.uri().path()) {
            (&Method::GET, "/metrics") => {}
            (&Method::GET, "/metrics/lemonade") => return self.lemonade_metrics().await,
            _ => return full(StatusCode::NOT_FOUND, "text/plain", "not found"),
        }
        let reported: BTreeMap<String, String> = self
            .control
            .engine_labels()
            .unwrap_or_default()
            .iter()
            .map(|(engine, label)| (engine.clone(), label::tags(label)))
            .collect();
        let mut loads: BTreeMap<String, (usize, usize)> = reported
            .keys()
            .map(|engine| (engine.clone(), (0, 0)))
            .collect();
        for (engine, (admitted, running, slots)) in self.engines.lock().iter() {
            let running = slots - running.available_permits();
            let held = slots + ENGINE_WAITING - admitted.available_permits();
            loads.insert(engine.clone(), (running, held.saturating_sub(running)));
        }
        let now = Instant::now();
        let mut waits = self.waits.lock();
        let engines: Vec<EngineLoad> = loads
            .iter()
            .map(|(engine, (running, waiting))| EngineLoad {
                name: engine,
                tags: reported.get(engine).map(String::as_str),
                running: *running,
                waiting: *waiting,
                longest_wait: waits
                    .get_mut(engine)
                    .map_or(Duration::ZERO, |w| w.longest(now)),
            })
            .collect();
        drop(waits);
        let text = self.metrics.encode(&Scrape {
            engines: &engines,
            users: self.control.users(),
            sessions: self.control.sessions(),
            control_current: self.control.current().is_ok(),
            certificate_expires,
            bodies_held: u64::from(self.body_budget_size).saturating_sub(
                u64::try_from(self.body_budget.available_permits()).unwrap_or(u64::MAX),
            ),
            body_budget: u64::from(self.body_budget_size),
        });
        full(
            StatusCode::OK,
            "application/openmetrics-text; version=1.0.0; charset=utf-8",
            text,
        )
    }

    /// Lemonade's own metrics, from each engine Service control knows, read with Lemonade's key
    /// so Prometheus needs none, relayed as `metrics::relay` keeps them. A Service that doesn't
    /// answer is left out; if none does, the scrape fails.
    async fn lemonade_metrics(&self) -> Response<Body> {
        let services = self.control.engine_services().unwrap_or_default();
        let scraped =
            futures::future::join_all(services.iter().map(|(service, endpoint)| async move {
                let Some(endpoint) = endpoint else {
                    tracing::warn!(service, "no ready endpoint to read Lemonade's metrics from");
                    return None;
                };
                let mut request = Request::get(format!("http://{endpoint}/metrics"));
                if let Some(key) = &self.lemonade_key {
                    request = request.header(AUTHORIZATION, format!("Bearer {key}"));
                }
                let request = request.body(Full::new(Bytes::new()).boxed()).ok()?;
                let read = async {
                    let response = self.client.request(request).await.ok()?;
                    if !response.status().is_success() {
                        return None;
                    }
                    Limited::new(response.into_body(), MAX_ANSWER)
                        .collect()
                        .await
                        .ok()
                };
                let Ok(Some(body)) = tokio::time::timeout(LEMONADE_METRICS_TIMEOUT, read).await
                else {
                    tracing::warn!(service, "couldn't read Lemonade's metrics");
                    return None;
                };
                String::from_utf8(body.to_bytes().into())
                    .ok()
                    .map(|text| (service.as_str(), text))
            }))
            .await;
        let answered: Vec<(&str, bool)> = services
            .keys()
            .zip(&scraped)
            .map(|(service, read)| (service.as_str(), read.is_some()))
            .collect();
        self.metrics.lemonade_scraped(&answered);
        let scraped: Vec<(&str, &str)> = scraped
            .iter()
            .flatten()
            .map(|(service, text)| (*service, text.as_str()))
            .collect();
        if scraped.is_empty() && !services.is_empty() {
            return full(
                StatusCode::BAD_GATEWAY,
                "text/plain",
                "no engine Service's Lemonade answered",
            );
        }
        full(
            StatusCode::OK,
            "text/plain; version=0.0.4; charset=utf-8",
            metrics::relay(&scraped),
        )
    }

    pub async fn handle<B>(
        self: Arc<Self>,
        request: Request<B>,
    ) -> Result<Response<Body>, Infallible>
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
        let served = match served(request.method(), &path, anthropic) {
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
            Served::Models | Served::Model => MODELS,
            Served::Tools => TOOLS,
        };
        // A caller without a valid key gets its refusal and loses the connection.
        let unauthenticated = |refusal: &Refusal| {
            self.metrics.request(name, "", refusal.code);
            let mut response = refused(refusal, anthropic);
            response
                .headers_mut()
                .insert(CONNECTION, HeaderValue::from_static("close"));
            response
        };
        let Some(key) = key else {
            return Ok(unauthenticated(&Refusal::invalid_key()));
        };
        let (user, label) = match self.control.check_key(&key) {
            Ok(holder) => (holder.user, holder.label),
            Err(reply) => return Ok(unauthenticated(&reply.into())),
        };
        let tags = label::tags(&label);
        let answered = match served {
            Served::Models => self
                .models(&key, None)
                .inspect(|_| self.metrics.request(name, &tags, "ok")),
            Served::Model => self
                .models(&key, path.strip_prefix(MODEL_PATH))
                .inspect(|_| self.metrics.request(name, &tags, "ok")),
            Served::Engine(route) => {
                self.forward(route, key, &user, &tags, arrived, request)
                    .await
            }
            Served::Tools => {
                let response = self.call_tools(key, &user, &label, request).await;
                let outcome = match response.extensions().get::<Refusal>() {
                    Some(refusal) => {
                        if !refusal.audited {
                            self.control.refused_before_open(&key, refusal.code);
                        }
                        refusal.code
                    }
                    None if response.status().is_success() => "ok",
                    None => "tools_error",
                };
                self.metrics.request(name, &tags, outcome);
                Ok(response)
            }
        };
        let response = answered.unwrap_or_else(|refusal| {
            if !refusal.audited {
                self.control.refused_before_open(&key, refusal.code);
            }
            self.metrics.request(name, &tags, refusal.code);
            refused(&refusal, anthropic)
        });
        // Once the session is known, every answer carries its label, refusals included.
        Ok(labeled(response, &label))
    }

    /// The models `key` may use, or with `one`, the one of them it names, which a model `key`
    /// may not use, or none at all, is refused the same as.
    fn models(&self, key: &KeyHash, one: Option<&str>) -> Result<Response<Body>, Refusal> {
        let list = self.control.list_models(key)?;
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
                    "no model of that name serves this key: use one that /v1/models lists",
                )
            })?,
        };
        Ok(full(StatusCode::OK, "application/json", body.to_string()))
    }

    /// Reads the body, of at most `max` bytes, once the share of the byte budget of `user` and the
    /// budget itself have room for it, and `user` reads fewer than `USER_READS` bodies.
    async fn read<B>(
        &self,
        user: &str,
        request: Request<B>,
        max: usize,
    ) -> Result<Received, Refusal>
    where
        B: http_body::Body<Data = Bytes>,
        B::Error: Into<BoxError>,
    {
        let too_large = || {
            Refusal::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "the request body is too large or was cut off",
            )
        };
        let length = body_limit(request.headers(), max).ok_or_else(too_large)?;
        let share_size = (self.body_budget_size / USER_SHARE).max(1);
        let (share, reads) = {
            let mut shares = self.user_shares.lock();
            // A person's entry goes once nothing holds or awaits its permits: a request holds its
            // share from before it waits for a read until its body is sent.
            shares.retain(|_, (share, _)| Arc::strong_count(share) > 1);
            shares
                .entry(user.to_owned())
                .or_insert_with(|| {
                    (
                        Arc::new(Semaphore::new(share_size as usize)),
                        Arc::new(Semaphore::new(USER_READS)),
                    )
                })
                .clone()
        };
        let wanted = u32::try_from(length.saturating_mul(2)).unwrap_or(u32::MAX);
        let deadline = Instant::now() + BODY_TIMEOUT;
        let user_busy = || {
            Refusal::new(
                StatusCode::TOO_MANY_REQUESTS,
                "user_bodies_busy",
                "this key's person is sending too many request bodies at once, across their keys; try again once one is read",
            )
        };
        let reading = tokio::time::timeout_at(deadline, reads.acquire_owned())
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(user_busy)?;
        let share =
            tokio::time::timeout_at(deadline, share.acquire_many_owned(wanted.min(share_size)))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or_else(user_busy)?;
        let budget = tokio::time::timeout_at(
            deadline,
            self.body_budget
                .clone()
                .acquire_many_owned(wanted.min(self.body_budget_size)),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| {
            Refusal::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "gateway_busy",
                "the gateway is reading too many requests; try again shortly",
            )
        })?;
        let accept = request.headers().get(ACCEPT).cloned();
        let content_type = request.headers().get(CONTENT_TYPE).cloned();
        let collected = tokio::time::timeout(
            BODY_TIMEOUT,
            Limited::new(request.into_body(), max).collect(),
        )
        .await
        .map_err(|_| {
            Refusal::new(
                StatusCode::REQUEST_TIMEOUT,
                "body_timeout",
                "the request body didn't arrive in time",
            )
        })?
        .map_err(|_| too_large())?;
        drop(reading);
        Ok(Received {
            accept,
            content_type,
            budget: (share, budget),
            body: collected.to_bytes(),
        })
    }

    /// Opens the request to `path`, once one of its model's engines at the key's label is ready,
    /// waiting up to `hold` while they're all unready.
    async fn open_held(
        &self,
        key: &KeyHash,
        model: &Name,
        path: &str,
    ) -> Result<RequestOpened, ErrorReply> {
        // The engines are read while it waits, and the request opened once, so a refusal writes one
        // audit line.
        let _ = self.ready_held(key, model, Some(path)).await;
        self.control.open_request(key, Some(model), Some(path))
    }

    /// One of `running`'s slots for a request to `deployment`, by `until`, or `Gone` once that
    /// engine no longer serves `model` at the key's label, as `changes` from before the request
    /// read its candidates show; it may have gone already.
    async fn slot(
        &self,
        key: &KeyHash,
        model: &Name,
        deployment: &str,
        running: Arc<Semaphore>,
        until: Instant,
        mut changes: watch::Receiver<u64>,
    ) -> Waited {
        let acquired = tokio::time::timeout_at(until, running.acquire_owned());
        tokio::pin!(acquired);
        if !self.control.still_ready(key, model, deployment) {
            return Waited::Gone;
        }
        loop {
            tokio::select! {
                slot = &mut acquired => {
                    let Ok(Ok(slot)) = slot else {
                        tracing::warn!(
                            deployment,
                            seconds = self.slot_wait.as_secs(),
                            "a request waited the slot wait for an engine that stayed full"
                        );
                        return Waited::Full;
                    };
                    return Waited::Slot(slot);
                }
                Ok(()) = changes.changed() => {
                    if !self.control.still_ready(key, model, deployment) {
                        return Waited::Gone;
                    }
                }
            }
        }
    }

    /// The ready engines the key's session may use for `model`, read again for a request already
    /// open, once one is ready, waiting up to `hold` while they're all unready.
    async fn ready_held(
        &self,
        key: &KeyHash,
        model: &Name,
        path: Option<&str>,
    ) -> Result<Vec<Candidate>, ErrorReply> {
        let held = Instant::now() + self.hold;
        let mut changes = self.control.updates();
        loop {
            match self.control.ready_now(key, model, path) {
                Err(reply) if reply.code == ErrorCode::NotReady && Instant::now() < held => {
                    if let Ok(Err(_)) = tokio::time::timeout_at(held, changes.changed()).await {
                        return Err(reply);
                    }
                }
                ready => return ready,
            }
        }
    }

    /// The ready engines read again for a request whose engine went, held as `ready_held` holds,
    /// but no later than `until`, the end of its slot wait.
    async fn reread(
        &self,
        key: &KeyHash,
        model: &Name,
        until: Instant,
    ) -> Result<Vec<Candidate>, Refusal> {
        match tokio::time::timeout_at(until, self.ready_held(key, model, None)).await {
            Ok(Ok(ready)) => Ok(ready),
            Ok(Err(reply)) => Err(reply.into()),
            Err(_) => Err(self.stayed_full(model)),
        }
    }

    /// The refusal of a request whose slot wait ran out, among however many engines.
    fn stayed_full(&self, model: &Name) -> Refusal {
        Refusal::new(
            StatusCode::TOO_MANY_REQUESTS,
            "engine_busy",
            format!(
                "the engine serving {model} at this key's label stayed full: this request waited {} s for a slot; try again shortly",
                self.slot_wait.as_secs(),
            ),
        )
    }

    /// Admits the opened request to one of its engines, waits for that engine's slot for at most
    /// the slot wait, and dispatches it there. An upgrade may replace the engine, or it may go
    /// unready, while the request waits: the same request then goes on among the engines that stand,
    /// within the same slot wait. A request that has to wait holds room for its `bytes` in the share
    /// the requests waiting at `tags` may hold, once, whichever engines it waits for. Every refusal
    /// ends the request through `guard`, which audits it.
    async fn dispatched(
        &self,
        key: &KeyHash,
        model: &Name,
        tags: &str,
        bytes: usize,
        opened: &mut RequestOpened,
        guard: Opened,
    ) -> Result<Dispatched, Refusal> {
        let not_ready = || {
            Refusal::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "not_ready",
                "the model's engine for this key isn't ready; try again shortly",
            )
        };
        let busy =
            |message: String| Refusal::new(StatusCode::TOO_MANY_REQUESTS, "engine_busy", message);
        let until = Instant::now() + self.slot_wait;
        let mut room = None;
        loop {
            // One slot wait in all, however many engines the request waits for.
            if Instant::now() >= until {
                return Err(guard.refuse(self.stayed_full(model)));
            }
            // Before the candidates are read, so no change after they are goes unseen.
            let changes = self.control.updates();
            let (candidate, place, running) = match self.admit(&opened.session, &opened.candidates)
            {
                Placed::Nowhere => return Err(guard.refuse(not_ready())),
                Placed::Busy => {
                    return Err(guard.refuse(busy(format!(
                        "every engine serving {model} at this key's label is full: each has all its slots running and {ENGINE_WAITING} more waiting; try again shortly",
                    ))));
                }
                Placed::Admitted {
                    candidate,
                    place,
                    running,
                } => (*candidate, place, running),
            };
            let waiting = Waiting::begin(self, &candidate.deployment);
            let waited = if let Ok(slot) = Arc::clone(&running).try_acquire_owned() {
                Waited::Slot(slot)
            } else {
                if room.is_none() {
                    room = self.waiting_room(tags, bytes);
                    if room.is_none() {
                        return Err(guard.refuse(busy("the requests waiting for engines at this key's label hold all the memory they may; try again shortly".to_owned())));
                    }
                }
                self.slot(key, model, &candidate.deployment, running, until, changes)
                    .await
            };
            drop(waiting);
            let slot = match waited {
                Waited::Slot(slot) => slot,
                Waited::Gone => {
                    drop(place);
                    opened.candidates = match self.reread(key, model, until).await {
                        Ok(ready) => ready,
                        Err(refusal) => return Err(guard.refuse(refusal)),
                    };
                    continue;
                }
                Waited::Full => return Err(guard.refuse(self.stayed_full(model))),
            };
            let Ok(deployment) = Name::new(candidate.deployment.as_str()) else {
                return Err(guard.refuse(not_ready()));
            };
            // The engine as dispatch authorized it, which may have changed since the request opened.
            match self.control.dispatch(key, guard.request, &deployment) {
                Ok(engine) => {
                    return Ok(Dispatched {
                        guard,
                        engine,
                        place,
                        slot,
                    });
                }
                Err(ErrorReply {
                    denial:
                        Some(
                            Denial::UnknownDeployment
                            | Denial::DeploymentNotReady { .. }
                            | Denial::NodeNotReady { .. },
                        ),
                    ..
                }) => {
                    drop((place, slot));
                    opened.candidates = match self.reread(key, model, until).await {
                        Ok(ready) => ready,
                        Err(refusal) => return Err(guard.refuse(refusal)),
                    };
                }
                Err(reply) => return Err(reply.into()),
            }
        }
    }

    /// `engine`'s answer to `upstream`, as it comes, or the code and message of why there's none. A
    /// replica, such as Plasm's front, can't tell that a client left, and goes on with an answer no
    /// one reads, so its whole exchange runs in a task of its own, which holds `held`, the engine's
    /// place and slot, until the answer ends, read or not; a Lemonade engine's runs here, and gives
    /// `held` back to the caller.
    async fn exchanged(
        &self,
        engine: &Candidate,
        upstream: Request<BoxBody<Bytes, Infallible>>,
        held: Held,
    ) -> Result<
        (Response<BoxBody<Bytes, std::io::Error>>, Option<Held>),
        (&'static str, &'static str),
    > {
        let asked = self.client.request(upstream);
        if !engine.replica {
            let response = head(tokio::time::timeout(self.headers_timeout, asked).await)?;
            return Ok((
                response.map(|body| body.map_err(std::io::Error::other).boxed()),
                Some(held),
            ));
        }
        let (answered, answer) = tokio::sync::oneshot::channel();
        // The client's waits are timed on its side; this task holds the slot until the engine ends.
        tokio::spawn(async move {
            let _held = held;
            let (parts, mut incoming) = match head(Ok(asked.await)) {
                Ok(response) => response.into_parts(),
                Err(no) => return drop(answered.send(Err(no))),
            };
            let (frames, mut read) = tokio::sync::mpsc::channel(1);
            let body = http_body_util::StreamBody::new(futures::stream::poll_fn(move |cx| {
                read.poll_recv(cx)
            }));
            drop(answered.send(Ok(Response::from_parts(parts, body.boxed()))));
            while let Some(frame) = incoming.frame().await {
                let failed = frame.is_err();
                // Once no one reads the answer, the rest is read to its end, unread.
                if !frames.is_closed() {
                    drop(frames.send(frame.map_err(std::io::Error::other)).await);
                }
                if failed {
                    return;
                }
            }
        });
        Ok((
            head(tokio::time::timeout(self.headers_timeout, answer).await)??,
            None,
        ))
    }

    /// A request to `engine` at `path`, carrying Lemonade's key to a Lemonade engine.
    fn to_engine(&self, engine: &Candidate, path: &str) -> http::request::Builder {
        let upstream = Request::post(format!("http://{}{path}", engine.endpoint));
        match self.lemonade_key.as_ref().filter(|_| !engine.replica) {
            Some(key) => upstream.header(AUTHORIZATION, format!("Bearer {key}")),
            None => upstream,
        }
    }

    /// Sends the request to its engine, and counts each answer it gives; a refusal it returns is
    /// counted by `handle`.
    async fn forward<B>(
        &self,
        route: Route,
        key: KeyHash,
        user: &str,
        tags: &str,
        arrived: Instant,
        request: Request<B>,
    ) -> Result<Response<Body>, Refusal>
    where
        B: http_body::Body<Data = Bytes>,
        B::Error: Into<BoxError>,
    {
        let Received {
            accept,
            content_type,
            mut budget,
            body,
        } = self.read(user, request, MAX_BODY).await?;
        let thinks = matches!(route, Route::ChatCompletions | Route::Responses);
        // A form moves in, so only its parts stay held, and its body is built once its engine is
        // known. A JSON body is checked in place, then built now, so one padded with whitespace
        // holds only what goes on while it waits; its engine's name and sampling go in once the
        // engine is known, which may not be the one it first waits for.
        let (requested, agent, sent_type, form, compact) = if route == Route::Transcriptions {
            let content_type = content_type.as_ref().and_then(|v| v.to_str().ok());
            let checked = fields::check_form(route, content_type, body).await?;
            let found = (checked.model.clone(), checked.tools, checked.content_type());
            (found.0, found.1, found.2, Some(checked), Vec::new())
        } else {
            let json = body;
            let checked = fields::check(route, &json)?;
            let compact = checked.body_for("");
            (
                checked.model.clone(),
                checked.tools,
                checked.content_type(),
                None,
                compact,
            )
        };
        // What it holds is its allocation, which may be more than its length, with room for a
        // name and a model card's sampling, as a charge can't grow while it waits.
        let held = if form.is_some() {
            budget.0.num_permits()
        } else {
            compact.capacity() + NAME_ROOM + if thinks { THINKING_ROOM } else { 0 }
        };
        for permit in [&mut budget.0, &mut budget.1] {
            drop(permit.split(permit.num_permits().saturating_sub(held)));
        }
        let model = Name::new(requested.as_str()).map_err(|_| {
            Refusal::new(
                StatusCode::BAD_REQUEST,
                "invalid_model",
                "the model name isn't valid",
            )
        })?;
        // The route's own path, however the client reached it.
        let path = PATHS
            .iter()
            .find(|(_, served)| matches!(served, Served::Engine(r) if *r == route))
            .map_or("", |(path, _)| *path);
        let mut opened = self.open_held(&key, &model, path).await?;
        let guard = Opened {
            control: self.control.clone(),
            key,
            request: opened.request,
            open: true,
        };
        let not_ready = || {
            Refusal::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "not_ready",
                "the model's engine for this key isn't ready; try again shortly",
            )
        };
        let Dispatched {
            guard,
            engine,
            place: admitted,
            slot: running,
        } = self
            .dispatched(&key, &model, tags, held, &mut opened, guard)
            .await?;
        self.remember(opened.session, engine.deployment.clone());
        let named = if engine.replica {
            engine.model.clone()
        } else {
            format!("user.{}", engine.deployment)
        };
        let sent = match form {
            Some(checked) => checked.body_for(&named),
            None => fields::for_engine(
                route,
                &compact,
                &named,
                engine.thinking.as_ref().filter(|_| thinks),
            )
            .ok_or_else(|| {
                Refusal::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "the gateway couldn't read the body it built",
                )
                .audited()
            })?,
        };
        drop(compact);
        for permit in [&mut budget.0, &mut budget.1] {
            drop(permit.split(permit.num_permits().saturating_sub(sent.capacity())));
        }
        let sent = Bytes::from(sent);
        let upstream = self
            .to_engine(&engine, path)
            .header(CONTENT_TYPE, sent_type)
            .header(ACCEPT, accept.unwrap_or(HeaderValue::from_static("*/*")))
            .body(
                Full::new(sent)
                    .map_frame(move |frame| {
                        // The budget comes back once the body is sent and dropped.
                        let _ = &budget;
                        frame
                    })
                    .boxed(),
            )
            .map_err(|_| not_ready().audited())?;
        let unreachable = |code, message: &str| {
            tracing::warn!(
                deployment = engine.deployment,
                code,
                "an engine didn't answer"
            );
            Refusal::new(StatusCode::BAD_GATEWAY, code, message).audited()
        };
        let cold = !engine.replica && !self.loaded.lock().engines.contains(&engine.deployment);
        let (response, held) = self
            .exchanged(&engine, upstream, (admitted, running))
            .await
            .map_err(|(code, message)| unreachable(code, message))?;
        let (parts, incoming) = response.into_parts();
        if matches!(
            parts.status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ) {
            tracing::warn!(deployment = engine.deployment, status = %parts.status, "the engine refused the gateway's request");
            return Err(Refusal::new(
                StatusCode::BAD_GATEWAY,
                "engine_misconfigured",
                "the model's engine refused the gateway; an operator needs to check it",
            )
            .audited());
        }
        let succeeded = parts.status.is_success();
        if succeeded {
            self.loaded.lock().engines.insert(engine.deployment.clone());
        }
        let media = parts
            .headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let streamed = media.starts_with("text/event-stream");
        // A failure whose body says nothing a client can show, as an empty one, gets the gateway's own.
        if !succeeded && !streamed && !media.starts_with("application/json") {
            tracing::warn!(deployment = engine.deployment, status = %parts.status, media, "the engine answered a failure with no JSON body");
            // An engine's failure, not a decision: the request ends as failed.
            return Err(Refusal::new(
                parts.status,
                "engine_error",
                format!(
                    "the model's engine answered {} with no JSON body to say why; {}",
                    parts.status.as_u16(),
                    if engine.replica {
                        "l8s logs replica shows its server's"
                    } else {
                        "l8s logs shows Lemonade's"
                    }
                ),
            )
            .audited());
        }
        // Only JSON names a model and reports usage, so only JSON is read whole: audio, or a
        // plain-text transcript, goes on byte for byte as it comes, however long.
        let mut out = if streamed || !media.starts_with("application/json") {
            let metrics = Arc::clone(&self.metrics);
            let tags = tags.to_owned();
            let deployment = engine.deployment.clone();
            let end = move |ended: Ended| {
                metrics.duration(route.as_str(), arrived.elapsed());
                metrics.tokens(&deployment, ended.usage);
                if let Some(first) = ended.first_output.filter(|_| succeeded) {
                    metrics.first_token(agent, first - arrived);
                }
                let (outcome, passed) = match (succeeded, ended.whole) {
                    (false, _) => {
                        guard.fail(ended.error.as_deref());
                        ("engine_error", Ok(()))
                    }
                    (true, false) => {
                        guard.fail(ended.error.as_deref());
                        let outcome = if ended.error.is_some() {
                            "engine_error"
                        } else {
                            "cut"
                        };
                        (outcome, Ok(()))
                    }
                    (true, true) => match guard.complete(Answer::Sent) {
                        Ok(()) => ("ok", Ok(())),
                        Err(refusal) => {
                            tracing::debug!(
                                code = refusal.code,
                                "an answer ended after its request no longer passed"
                            );
                            (refusal.code, Err(refusal.code))
                        }
                    },
                };
                metrics.request(route.as_str(), &tags, outcome);
                passed
            };
            if streamed {
                let (silence, pings) = if route == Route::Messages {
                    (self.idle_timeout.max(self.headers_timeout), true)
                } else {
                    (self.idle_timeout, false)
                };
                let end: End = Box::new(move |ended| _ = end(ended));
                Response::new(pumped(
                    Tracked::new(incoming, end, silence, pings, requested),
                    held,
                ))
            } else {
                let settle: Settle = Box::new(move |whole| {
                    end(Ended {
                        whole,
                        usage: Usage::default(),
                        first_output: None,
                        error: None,
                    })
                    .map_err(BoxError::from)
                });
                Response::new(pumped(
                    Passed::new(incoming, self.idle_timeout, None, Some(settle)),
                    held,
                ))
            }
        } else {
            let answer = Limited::new(
                Passed::new(incoming, self.idle_timeout, None, None),
                MAX_ANSWER,
            )
            .collect()
            .await
            .map_err(|_| {
                unreachable(
                    "engine_answer_truncated",
                    "the model's engine stopped before its answer was whole",
                )
            })?
            .to_bytes();
            self.metrics.tokens(
                &engine.deployment,
                fields::usage(&answer).unwrap_or_default(),
            );
            let answer = match fields::for_client(&answer, &requested) {
                Ok(given) => given.map_or(answer, Bytes::from),
                Err(fields::Unreadable) => {
                    return Err(unreachable(
                        "engine_answer_unreadable",
                        "the model's engine answered with JSON the gateway can't read",
                    ));
                }
            };
            drop(held);
            // Nothing is sent yet, so an answer whose request no longer passes is withheld.
            if succeeded {
                guard.complete(Answer::Held)?;
            }
            let outcome = if succeeded { "ok" } else { "engine_error" };
            self.metrics.request(route.as_str(), tags, outcome);
            self.metrics.duration(route.as_str(), arrived.elapsed());
            Response::new(Full::new(answer).map_err(|never| match never {}).boxed())
        };
        *out.status_mut() = parts.status;
        for name in [CONTENT_TYPE, CACHE_CONTROL] {
            if let Some(value) = parts.headers.get(&name) {
                out.headers_mut().insert(name, value.clone());
            }
        }
        out.headers_mut().insert(
            preload::COLD_START,
            HeaderValue::from_static(if cold { "true" } else { "false" }),
        );
        Ok(out)
    }
}

/// An engine's answer's head, or the code and message of why there's none.
fn head<T, E>(
    asked: Result<Result<T, E>, tokio::time::error::Elapsed>,
) -> Result<T, (&'static str, &'static str)> {
    match asked {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(_)) => Err(("engine_unreachable", "the model's engine didn't answer")),
        Err(_) => Err(("engine_timeout", "the model's engine didn't answer in time")),
    }
}

/// `answer`, read in a task of its own up to `TAIL` bytes ahead of its client, so it ends, and
/// gives back `held`, its engine's slot, when its engine is done rather than when its client is.
/// Each piece goes on in copies of at most `TAIL`, so no more than that, in memory too, waits for
/// the client once the slot is back. Its client leaving ends it at once.
fn pumped<B, H>(mut answer: B, held: H) -> Body
where
    B: http_body::Body<Data = Bytes, Error = BoxError> + Send + Unpin + 'static,
    H: Send + 'static,
{
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let room = Arc::new(Semaphore::new(TAIL));
    tokio::spawn(async move {
        let _held = held;
        loop {
            let frame = tokio::select! {
                frame = answer.frame() => frame,
                () = sender.closed() => return,
            };
            let Some(frame) = frame else {
                return;
            };
            let failed = frame.is_err();
            // Copied one at a time, as each finds room: a slice would keep its whole allocation,
            // which can be far longer than the slice once an event's rewrite has shrunk it.
            let pieces: Box<dyn Iterator<Item = Result<Frame<Bytes>, BoxError>> + Send> =
                match frame.map(Frame::into_data) {
                    Ok(Ok(data)) => Box::new((0..data.len()).step_by(TAIL).map(move |at| {
                        let piece = data.slice(at..data.len().min(at + TAIL));
                        Ok(Frame::data(Bytes::copy_from_slice(&piece)))
                    })),
                    Ok(Err(frame)) => Box::new(std::iter::once(Ok(frame))),
                    Err(error) => Box::new(std::iter::once(Err(error))),
                };
            for piece in pieces {
                let size = piece
                    .as_ref()
                    .ok()
                    .and_then(Frame::data_ref)
                    .map_or(0, Bytes::len);
                let taken = tokio::select! {
                    taken = Arc::clone(&room).acquire_many_owned(u32::try_from(size).unwrap_or(u32::MAX)) => taken,
                    () = sender.closed() => return,
                };
                let Ok(taken) = taken else {
                    return;
                };
                if sender.send((piece, taken)).is_err() {
                    return;
                }
            }
            if failed {
                return;
            }
        }
    });
    http_body_util::StreamBody::new(futures::stream::poll_fn(move |cx| {
        receiver
            .poll_recv(cx)
            .map(|taken| taken.map(|(frame, _room)| frame))
    }))
    .boxed()
}

/// What an engine's event stream has said so far, line by line: whether its last event ends an
/// answer, as `data: [DONE]`, Anthropic's `message_stop`, the Responses API's `response.completed`,
/// `response.incomplete`, and `response.failed`, and an event that reports an error do. Each line
/// goes on once it's whole, naming only the model the client asked for.
pub struct Events {
    /// The model as the client named it.
    model: String,
    /// The line being read.
    line: Vec<u8>,
    /// Whether the last line ended at a carriage return, so a line feed next ends it too.
    after_cr: bool,
    /// Whether the event being read ends an answer, once it has a field.
    event: Option<bool>,
    /// Whether the last event closed by its blank line ends an answer; one left open is
    /// discarded, as the event stream format says.
    pub ended: bool,
    pub usage: Usage,
    /// When the first event that carries generated output went on.
    pub first_output: Option<Instant>,
    /// The kind of error the first event that reports one gave, as `fields::engine_error` reads it.
    pub error: Option<String>,
}

impl Events {
    /// A stream's reader, for a client that asked for `model`.
    pub fn new(model: String) -> Self {
        Self {
            model,
            line: Vec::new(),
            after_cr: false,
            event: None,
            ended: false,
            usage: Usage::default(),
            first_output: None,
            error: None,
        }
    }

    /// Reads `bytes`, and gives back the lines they end, as they go on; why not, once a line is
    /// longer than any answer read whole, or its data can't be read to give the client. A line ends
    /// at a carriage return, a line feed, or both, as the event stream format says.
    pub fn read(&mut self, bytes: &[u8]) -> Result<Vec<u8>, &'static str> {
        let mut out = Vec::with_capacity(self.line.len() + bytes.len());
        for piece in bytes.split_inclusive(|byte| matches!(byte, b'\n' | b'\r')) {
            if std::mem::take(&mut self.after_cr) && piece == b"\n" {
                out.push(b'\n');
                continue;
            }
            self.line.extend_from_slice(piece);
            if self.line.len() > MAX_ANSWER {
                return Err("an engine's line was too long");
            }
            if let Some(&end @ (b'\n' | b'\r')) = piece.last() {
                self.after_cr = end == b'\r';
                self.take(&mut out, true).map_err(
                    |fields::Unreadable| "an engine's event wasn't JSON the gateway reads",
                )?;
            }
        }
        Ok(out)
    }

    /// The line a stream's end left open, as it goes on; withheld if it can't be read, as clients
    /// discard a line left open.
    pub fn rest(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.line.is_empty() {
            _ = self.take(&mut out, false);
        }
        out
    }

    /// Puts the line being read in `out`, its `data` as `fields::for_client` gives it, unless
    /// that can't read it. A `closed` line, one its line ending ended, also counts toward its event.
    fn take(&mut self, out: &mut Vec<u8>, closed: bool) -> Result<(), fields::Unreadable> {
        let line = std::mem::take(&mut self.line);
        let text = line
            .strip_suffix(b"\n")
            .or_else(|| line.strip_suffix(b"\r"))
            .unwrap_or(&line);
        let (field, value) =
            text.split_at(text.iter().position(|b| *b == b':').unwrap_or(text.len()));
        let value = value.strip_prefix(b":").unwrap_or(value);
        let value = value.strip_prefix(b" ").unwrap_or(value);
        let reported = if field == b"data" {
            fields::engine_error(value)
        } else {
            None
        };
        if closed && text.is_empty() {
            self.ended = self.event.take().unwrap_or(self.ended);
        } else if closed && !field.is_empty() {
            let ends = (field == b"data" && value == b"[DONE]")
                || reported.is_some()
                || (field == b"event"
                    && matches!(
                        value,
                        b"message_stop"
                            | b"response.completed"
                            | b"response.incomplete"
                            | b"response.failed"
                    ));
            self.event = Some(self.event.unwrap_or(false) || ends);
        }
        if field == b"data" {
            if self.first_output.is_none() && fields::carries_output(value) {
                self.first_output = Some(Instant::now());
            }
            if let Some(usage) = fields::usage(value) {
                self.usage.update(usage);
            }
            if self.error.is_none() {
                self.error = reported;
            }
        }
        let given = if field == b"data" && value != b"[DONE]" {
            fields::for_client(value, &self.model)?
        } else {
            None
        };
        match given {
            Some(data) => {
                let (head, _) = text.split_at(text.len() - value.len());
                let (_, ending) = line.split_at(text.len());
                out.extend_from_slice(head);
                out.extend_from_slice(data.as_bytes());
                out.extend_from_slice(ending);
            }
            None => out.extend_from_slice(&line),
        }
        Ok(())
    }
}

/// An engine's streamed answer, passed on line by line as each is whole, naming only the model the
/// client asked for. `end` learns, once, its usage, when its first output went on, the kind of error
/// it reported, and whether it was whole: yes at its end if its last event ends an answer and none
/// reported an error; no otherwise, on an error, after `idle_timeout` of silence, or if the client
/// went away first. An answer that ends without that last event ends in an error, so its client sees
/// it cut off rather than whole. With `ping`, a ping event goes out each `PING_EVERY` the engine is
/// silent between events, though not as the engine's output.
struct Tracked<B> {
    inner: B,
    end: Option<End>,
    idle_timeout: Duration,
    idle: Pin<Box<Sleep>>,
    ping: Option<Pin<Box<Sleep>>>,
    events: Events,
}

impl<B> Tracked<B> {
    fn new(inner: B, end: End, idle_timeout: Duration, pings: bool, model: String) -> Self {
        Self {
            inner,
            end: Some(end),
            idle_timeout,
            idle: Box::pin(tokio::time::sleep(idle_timeout)),
            ping: pings.then(|| Box::pin(tokio::time::sleep(PING_EVERY))),
            events: Events::new(model),
        }
    }

    fn finish(&mut self, whole: bool) {
        if let Some(end) = self.end.take() {
            end(Ended {
                whole: whole && self.events.ended && self.events.error.is_none(),
                usage: self.events.usage,
                first_output: self.events.first_output,
                error: self.events.error.take(),
            });
        }
    }
}

impl<B> http_body::Body for Tracked<B>
where
    B: http_body::Body<Data = Bytes> + Unpin,
    B::Error: Into<BoxError>,
{
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        loop {
            match Pin::new(&mut self.inner).poll_frame(cx) {
                Poll::Ready(None) => {
                    self.finish(true);
                    let rest = self.events.rest();
                    if !rest.is_empty() {
                        return Poll::Ready(Some(Ok(Frame::data(Bytes::from(rest)))));
                    }
                    return Poll::Ready(
                        (!self.events.ended).then(|| {
                            Err("the engine ended its answer before its last event".into())
                        }),
                    );
                }
                Poll::Ready(Some(Ok(frame))) => {
                    let data = match frame.into_data() {
                        Ok(data) => data,
                        Err(frame) => return Poll::Ready(Some(Ok(frame))),
                    };
                    let mut out = match self.events.read(&data) {
                        Ok(out) => out,
                        Err(why) => {
                            self.finish(false);
                            return Poll::Ready(Some(Err(why.into())));
                        }
                    };
                    // hyper may stop polling once the body says it's at its end, so the last frame counts too.
                    if self.inner.is_end_stream() {
                        self.finish(true);
                        out.extend(self.events.rest());
                    } else {
                        let deadline = Instant::now() + self.idle_timeout;
                        self.idle.as_mut().reset(deadline);
                    }
                    if let Some(ping) = self.ping.as_mut() {
                        ping.as_mut().reset(Instant::now() + PING_EVERY);
                    }
                    if !out.is_empty() {
                        return Poll::Ready(Some(Ok(Frame::data(Bytes::from(out)))));
                    }
                }
                Poll::Ready(Some(Err(error))) => {
                    self.finish(false);
                    return Poll::Ready(Some(Err(error.into())));
                }
                Poll::Pending => {
                    if self.end.is_some() && self.idle.as_mut().poll(cx).is_ready() {
                        self.finish(false);
                        return Poll::Ready(Some(Err("the engine went silent".into())));
                    }
                    let this = &mut *self;
                    if this.end.is_some()
                        && let Some(ping) = this.ping.as_mut()
                        && ping.as_mut().poll(cx).is_ready()
                    {
                        ping.as_mut().reset(Instant::now() + PING_EVERY);
                        // Polled once more, so the next ping wakes this body.
                        _ = ping.as_mut().poll(cx);
                        // Between a carriage return and its line feed, the line has ended, and the line
                        // feed that may follow the ping is a blank line, which dispatches no event.
                        if this.events.line.is_empty() && this.events.event.is_none() {
                            return Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(PING)))));
                        }
                    }
                    return Poll::Pending;
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        // An unfinished answer is polled once more, for its error.
        self.end.is_none() && self.inner.is_end_stream() && self.events.ended
    }
}

impl<B> Drop for Tracked<B> {
    fn drop(&mut self) {
        self.finish(false);
    }
}

/// Told once whether a passed-on answer was whole; an error it gives ends the answer instead.
type Settle = Box<dyn FnOnce(bool) -> Result<(), BoxError> + Send + Sync>;

/// An answer passed on as it comes, ended with an error after `timeout` of silence. `end` learns,
/// once, whether it was whole: yes at its end; no on an error, after the silence, or if the client
/// went away first. At the end, an error from `end` takes the place of the last frame.
struct Passed<B> {
    inner: B,
    timeout: Duration,
    silence: Pin<Box<Sleep>>,
    /// A tool call's admission, given back when its answer ends.
    _held: Option<OwnedSemaphorePermit>,
    end: Option<Settle>,
}

impl<B> Passed<B> {
    fn new(
        inner: B,
        timeout: Duration,
        held: Option<OwnedSemaphorePermit>,
        end: Option<Settle>,
    ) -> Self {
        Self {
            inner,
            timeout,
            silence: Box::pin(tokio::time::sleep(timeout)),
            _held: held,
            end,
        }
    }

    fn settle(&mut self, whole: bool) -> Result<(), BoxError> {
        self.end.take().map_or(Ok(()), |end| end(whole))
    }
}

impl<B> http_body::Body for Passed<B>
where
    B: http_body::Body<Data = Bytes> + Unpin,
    B::Error: Into<BoxError>,
{
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        match Pin::new(&mut self.inner).poll_frame(cx) {
            Poll::Ready(None) => Poll::Ready(self.settle(true).err().map(Err)),
            Poll::Ready(Some(Ok(frame))) => {
                // hyper may stop polling once the body says it's at its end, so the last frame counts too.
                if self.inner.is_end_stream()
                    && let Err(error) = self.settle(true)
                {
                    return Poll::Ready(Some(Err(error)));
                }
                let deadline = Instant::now() + self.timeout;
                self.silence.as_mut().reset(deadline);
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(error))) => {
                _ = self.settle(false);
                Poll::Ready(Some(Err(error.into())))
            }
            Poll::Pending if self.silence.as_mut().poll(cx).is_ready() => {
                _ = self.settle(false);
                Poll::Ready(Some(Err("the answer went silent".into())))
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.end.is_none() && self.inner.is_end_stream()
    }
}

impl<B> Drop for Passed<B> {
    fn drop(&mut self) {
        _ = self.settle(false);
    }
}

#[cfg(all(test, feature = "shuttle"))]
mod schedules;

#[cfg(all(test, not(feature = "shuttle")))]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use control::crd::{
        Checkpoint, EngineKind, Model, ModelDeployment, ModelDeploymentSpec, ModelSpec, Sampling,
        ServiceRef, Session, SessionSpec, Thinking, Tool, User, UserSpec,
    };
    use control::{DEFAULT_MAX_SESSION_LIFETIME, ErrorCode, ErrorReply, Stores};
    use futures::stream::{self, StreamExt};
    use http::header::SET_COOKIE;
    use http_body_util::{Empty, StreamBody};
    use k8s_openapi::api::core::v1::{Node, NodeCondition, NodeSpec, NodeStatus};
    use k8s_openapi::api::discovery::v1::{
        Endpoint, EndpointConditions, EndpointPort, EndpointSlice,
    };
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
    use k8s_openapi::jiff::{SignedDuration, Timestamp};
    use kube::Resource;
    use kube::runtime::reflector::{self, store::Writer};
    use kube::runtime::watcher;
    use policy::Denial;
    use rustls::pki_types::pem::PemObject;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    const NAMESPACE: &str = "lemonade";
    const KEY: &str = "l8s-test";
    const OTHER_KEY: &str = "l8s-test-other";
    const IDLE: Duration = Duration::from_secs(60);
    const ROOMY: u32 = 1 << 30;
    const PARALLEL: usize = 4;

    fn tracked<B>(inner: B) -> (Tracked<B>, Arc<StdMutex<Vec<bool>>>) {
        let ends = Arc::new(StdMutex::new(Vec::new()));
        let seen = Arc::clone(&ends);
        let body = Tracked::new(
            inner,
            Box::new(move |ended: Ended| seen.lock().unwrap().push(ended.whole)),
            IDLE,
            false,
            "Qwen3-0.6B".to_owned(),
        );
        (body, ends)
    }

    /// What a log writer has written so far.
    #[derive(Clone, Default)]
    pub(super) struct Captured(Arc<StdMutex<Vec<u8>>>);

    impl io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A JSON log of this thread's events to `writer`, while the guards live. Tracing caches each
    /// callsite's interest from whichever thread hits it first, as other tests' threads do with no
    /// subscriber: a second dispatcher keeps it per event, and the rebuild drops what's cached.
    pub(super) fn log_json<W>(writer: W) -> (tracing::Dispatch, tracing::subscriber::DefaultGuard)
    where
        W: for<'w> tracing_subscriber::fmt::MakeWriter<'w> + Send + Sync + 'static,
    {
        let second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .json()
                .with_writer(writer)
                .finish(),
        );
        tracing::callsite::rebuild_interest_cache();
        (second, guard)
    }

    fn meta(name: &str) -> ObjectMeta {
        ObjectMeta {
            name: Some(name.to_owned()),
            namespace: Some(NAMESPACE.to_owned()),
            uid: Some(format!("uid-{name}")),
            creation_timestamp: Some(Time(Timestamp::now())),
            ..ObjectMeta::default()
        }
    }

    fn put<K: Resource<DynamicType = ()> + Clone>(writer: &mut Writer<K>, object: K) {
        writer.apply_watcher_event(&watcher::Event::Apply(object));
    }

    /// Control with caches as its watches fill them: alice, cleared for finance, holds a finance
    /// session under `KEY`, and engine-finance serves model Qwen3-0.6B to finance, ready behind
    /// Service lemonade-lemonade on node-a, at the returned listener's address.
    fn control() -> (Control, Writer<Session>, std::net::TcpListener) {
        let (control, sessions, _models, mut engines) = hosts(1);
        (control, sessions, engines.remove(0))
    }

    /// `control()` over `count` hosts: from the second on, engine-finance-1 and onward serve the
    /// same model to finance on node-1 and onward, each behind a Service of its own at its own
    /// listener, and alice holds a second finance session, under `OTHER_KEY`; with the writers of
    /// its sessions and models.
    fn hosts(
        count: usize,
    ) -> (
        Control,
        Writer<Session>,
        Writer<Model>,
        Vec<std::net::TcpListener>,
    ) {
        let engines: Vec<std::net::TcpListener> = (0..count)
            .map(|_| {
                let engine = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                engine.set_nonblocking(true).unwrap();
                engine
            })
            .collect();
        let (users, mut users_writer) = reflector::store();
        let (sessions, mut sessions_writer) = reflector::store();
        let (models, mut models_writer) = reflector::store();
        let (deployments, mut deployments_writer) = reflector::store();
        let (nodes, mut nodes_writer) = reflector::store();
        let (endpoint_slices, mut endpoint_slices_writer) = reflector::store();
        let client =
            kube::Client::try_from(kube::Config::new("http://127.0.0.1:1".parse().unwrap()))
                .unwrap();
        let control = Control::new(
            Stores {
                users,
                sessions,
                models,
                deployments,
                nodes,
                endpoint_slices,
                tools: reflector::store().0,
            },
            kube::Api::namespaced(client, NAMESPACE),
            NAMESPACE,
            DEFAULT_MAX_SESSION_LIFETIME,
        );
        for (i, engine) in engines.iter().enumerate() {
            let (user, mut session, model, mut deployment, mut node, mut slice) =
                objects(engine.local_addr().unwrap().port());
            if i > 0 {
                session.metadata.name = Some(String::from(KeyHash::of(OTHER_KEY)));
                session.metadata.uid = Some("uid-other-session".to_owned());
                let service = format!("lemonade-lemonade-{i}");
                deployment.metadata = meta(&format!("engine-finance-{i}"));
                deployment.spec.node = format!("node-{i}");
                deployment.spec.engine_service = Some(ServiceRef {
                    name: service.clone(),
                });
                node.metadata.name = Some(format!("node-{i}"));
                node.metadata.uid = Some(format!("uid-node-{i}"));
                slice.metadata = ObjectMeta {
                    labels: Some(BTreeMap::from([(
                        "kubernetes.io/service-name".to_owned(),
                        service.clone(),
                    )])),
                    ..meta(&format!("{service}-abcde"))
                };
                for endpoint in slice.endpoints.iter_mut().flatten() {
                    endpoint.node_name = Some(format!("node-{i}"));
                }
            }
            put(&mut sessions_writer, session);
            put(&mut users_writer, user);
            put(&mut models_writer, model);
            put(&mut deployments_writer, deployment);
            put(&mut nodes_writer, node);
            put(&mut endpoint_slices_writer, slice);
        }
        control.observe::<User>(&Ok(watcher::Event::InitDone));
        control.observe::<Session>(&Ok(watcher::Event::InitDone));
        control.observe::<Model>(&Ok(watcher::Event::InitDone));
        control.observe::<ModelDeployment>(&Ok(watcher::Event::InitDone));
        control.observe::<Node>(&Ok(watcher::Event::InitDone));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        control.observe::<Tool>(&Ok(watcher::Event::InitDone));
        control.registrations(engines.iter().enumerate().map(|(i, engine)| {
            let deployment = if i == 0 {
                "engine-finance".to_owned()
            } else {
                format!("engine-finance-{i}")
            };
            (
                engine.local_addr().unwrap().to_string(),
                Some(BTreeSet::from([deployment])),
            )
        }));
        (control, sessions_writer, models_writer, engines)
    }

    /// Control with an engine per label of `labels`, engine-<label>, serving Qwen3-0.6B on node-a,
    /// cordoned if `cordoned`, behind a Service of its own at the returned listener, and `people`:
    /// each a name, the one label they're cleared for, and their keys there.
    fn world(
        labels: &[&str],
        people: &[(&str, &str, &[&str])],
        cordoned: bool,
    ) -> (Control, Vec<tokio::net::TcpListener>) {
        let (users, mut users_writer) = reflector::store();
        let (sessions, mut sessions_writer) = reflector::store();
        let (models, mut models_writer) = reflector::store();
        let (deployments, mut deployments_writer) = reflector::store();
        let (nodes, mut nodes_writer) = reflector::store();
        let (endpoint_slices, mut endpoint_slices_writer) = reflector::store();
        let client =
            kube::Client::try_from(kube::Config::new("http://127.0.0.1:1".parse().unwrap()))
                .unwrap();
        let control = Control::new(
            Stores {
                users,
                sessions,
                models,
                deployments,
                nodes,
                endpoint_slices,
                tools: reflector::store().0,
            },
            kube::Api::namespaced(client, NAMESPACE),
            NAMESPACE,
            DEFAULT_MAX_SESSION_LIFETIME,
        );
        let mut engines = Vec::new();
        for (i, label) in labels.iter().enumerate() {
            let engine = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            engine.set_nonblocking(true).unwrap();
            let (_, _, mut model, mut deployment, mut node, mut slice) =
                objects(engine.local_addr().unwrap().port());
            node.spec = Some(NodeSpec {
                unschedulable: Some(cordoned),
                ..NodeSpec::default()
            });
            engines.push(tokio::net::TcpListener::from_std(engine).unwrap());
            if i == 0 {
                model.spec.approved_for = labels.iter().map(|l| (*l).to_owned()).collect();
                put(&mut models_writer, model);
                put(&mut nodes_writer, node);
            }
            let service = format!("lemonade-{label}");
            deployment.metadata = meta(&format!("engine-{label}"));
            deployment.spec.trusted_for = vec![(*label).to_owned()];
            deployment.spec.engine_service = Some(ServiceRef {
                name: service.clone(),
            });
            slice.metadata = ObjectMeta {
                labels: Some(BTreeMap::from([(
                    "kubernetes.io/service-name".to_owned(),
                    service.clone(),
                )])),
                ..meta(&format!("{service}-abcde"))
            };
            put(&mut deployments_writer, deployment);
            put(&mut endpoint_slices_writer, slice);
        }
        for (name, label, keys) in people {
            let user = User {
                metadata: meta(name),
                spec: UserSpec {
                    clearance: vec![(*label).to_owned()],
                },
            };
            for key in *keys {
                put(
                    &mut sessions_writer,
                    Session {
                        metadata: ObjectMeta {
                            owner_references: user.owner_ref(&()).map(|owner| vec![owner]),
                            ..meta(&String::from(KeyHash::of(key)))
                        },
                        spec: SessionSpec {
                            label: vec![(*label).to_owned()],
                            expires_at: Time(Timestamp::now() + SignedDuration::from_hours(1)),
                        },
                    },
                );
            }
            put(&mut users_writer, user);
        }
        control.observe::<User>(&Ok(watcher::Event::InitDone));
        control.observe::<Session>(&Ok(watcher::Event::InitDone));
        control.observe::<Model>(&Ok(watcher::Event::InitDone));
        control.observe::<ModelDeployment>(&Ok(watcher::Event::InitDone));
        control.observe::<Node>(&Ok(watcher::Event::InitDone));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        control.observe::<Tool>(&Ok(watcher::Event::InitDone));
        // Each Lemonade has registered its engine, which takes work only then.
        control.registrations(labels.iter().zip(&engines).map(|(label, engine)| {
            (
                engine.local_addr().unwrap().to_string(),
                Some(BTreeSet::from([format!("engine-{label}")])),
            )
        }));
        (control, engines)
    }

    /// Control with one replica engine, engine-finance, serving Qwen3-0.6B's chat completions on
    /// node-a with `slots` slots, which no Lemonade registers, and the listener it answers on.
    fn replica(slots: u16) -> (Control, std::net::TcpListener) {
        let engine = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        engine.set_nonblocking(true).unwrap();
        let (user, session, mut model, mut deployment, node, slice) =
            objects(engine.local_addr().unwrap().port());
        model.spec.engine = EngineKind::Replica;
        model.spec.routes = Some(vec!["/v1/chat/completions".to_owned()]);
        deployment.spec.slots = Some(slots);
        let (users, mut users_writer) = reflector::store();
        let (sessions, mut sessions_writer) = reflector::store();
        let (models, mut models_writer) = reflector::store();
        let (deployments, mut deployments_writer) = reflector::store();
        let (nodes, mut nodes_writer) = reflector::store();
        let (endpoint_slices, mut slices_writer) = reflector::store();
        let client =
            kube::Client::try_from(kube::Config::new("http://127.0.0.1:1".parse().unwrap()))
                .unwrap();
        let control = Control::new(
            Stores {
                users,
                sessions,
                models,
                deployments,
                nodes,
                endpoint_slices,
                tools: reflector::store().0,
            },
            kube::Api::namespaced(client, NAMESPACE),
            NAMESPACE,
            DEFAULT_MAX_SESSION_LIFETIME,
        );
        put(&mut users_writer, user);
        put(&mut sessions_writer, session);
        put(&mut models_writer, model);
        put(&mut deployments_writer, deployment);
        put(&mut nodes_writer, node);
        put(&mut slices_writer, slice);
        control.observe::<User>(&Ok(watcher::Event::InitDone));
        control.observe::<Session>(&Ok(watcher::Event::InitDone));
        control.observe::<Model>(&Ok(watcher::Event::InitDone));
        control.observe::<ModelDeployment>(&Ok(watcher::Event::InitDone));
        control.observe::<Node>(&Ok(watcher::Event::InitDone));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        control.observe::<Tool>(&Ok(watcher::Event::InitDone));
        (control, engine)
    }

    /// `control()` with its one engine's endpoint not ready, and the writer of its
    /// `EndpointSlice` and the slice, for a test to make it ready, and of its `ModelDeployment`s
    /// and `Model`s.
    fn unready() -> (
        Control,
        Writer<EndpointSlice>,
        EndpointSlice,
        Writer<ModelDeployment>,
        std::net::TcpListener,
        Writer<Model>,
    ) {
        let engine = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        engine.set_nonblocking(true).unwrap();
        let (user, session, model, deployment, node, mut slice) =
            objects(engine.local_addr().unwrap().port());
        let (users, mut users_writer) = reflector::store();
        let (sessions, mut sessions_writer) = reflector::store();
        let (models, mut models_writer) = reflector::store();
        let (deployments, mut deployments_writer) = reflector::store();
        let (nodes, mut nodes_writer) = reflector::store();
        let (endpoint_slices, mut slices_writer) = reflector::store();
        let client =
            kube::Client::try_from(kube::Config::new("http://127.0.0.1:1".parse().unwrap()))
                .unwrap();
        let control = Control::new(
            Stores {
                users,
                sessions,
                models,
                deployments,
                nodes,
                endpoint_slices,
                tools: reflector::store().0,
            },
            kube::Api::namespaced(client, NAMESPACE),
            NAMESPACE,
            DEFAULT_MAX_SESSION_LIFETIME,
        );
        let ready = slice.clone();
        for endpoint in slice.endpoints.iter_mut().flatten() {
            endpoint.conditions = Some(EndpointConditions {
                ready: Some(false),
                ..EndpointConditions::default()
            });
        }
        put(&mut users_writer, user);
        put(&mut sessions_writer, session);
        put(&mut models_writer, model);
        put(&mut deployments_writer, deployment);
        put(&mut nodes_writer, node);
        put(&mut slices_writer, slice);
        control.observe::<User>(&Ok(watcher::Event::InitDone));
        control.observe::<Session>(&Ok(watcher::Event::InitDone));
        control.observe::<Model>(&Ok(watcher::Event::InitDone));
        control.observe::<ModelDeployment>(&Ok(watcher::Event::InitDone));
        control.observe::<Node>(&Ok(watcher::Event::InitDone));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        control.observe::<Tool>(&Ok(watcher::Event::InitDone));
        control.registrations([(
            engine.local_addr().unwrap().to_string(),
            Some(BTreeSet::from(["engine-finance".to_owned()])),
        )]);
        (
            control,
            slices_writer,
            ready,
            deployments_writer,
            engine,
            models_writer,
        )
    }

    /// Control before its watches have listed anything, so it can't decide.
    fn unlisted() -> Control {
        let client =
            kube::Client::try_from(kube::Config::new("http://127.0.0.1:1".parse().unwrap()))
                .unwrap();
        Control::new(
            Stores {
                users: reflector::store().0,
                sessions: reflector::store().0,
                models: reflector::store().0,
                deployments: reflector::store().0,
                nodes: reflector::store().0,
                endpoint_slices: reflector::store().0,
                tools: reflector::store().0,
            },
            kube::Api::namespaced(client, NAMESPACE),
            NAMESPACE,
            DEFAULT_MAX_SESSION_LIFETIME,
        )
    }

    fn objects(port: u16) -> (User, Session, Model, ModelDeployment, Node, EndpointSlice) {
        let alice = User {
            metadata: meta("alice"),
            spec: UserSpec {
                clearance: vec!["finance".to_owned()],
            },
        };
        let session = Session {
            metadata: ObjectMeta {
                owner_references: alice.owner_ref(&()).map(|owner| vec![owner]),
                ..meta(&String::from(KeyHash::of(KEY)))
            },
            spec: SessionSpec {
                label: vec!["finance".to_owned()],
                expires_at: Time(Timestamp::now() + SignedDuration::from_hours(1)),
            },
        };
        let model = Model {
            metadata: meta("qwen3"),
            spec: ModelSpec {
                name: "Qwen3-0.6B".to_owned(),
                recipe: "llamacpp".to_owned(),
                engine: EngineKind::Lemonade,
                routes: None,
                recipe_options: None,
                labels: Vec::new(),
                source: "huggingface".to_owned(),
                checkpoints: BTreeMap::from([(
                    "main".to_owned(),
                    Checkpoint {
                        checkpoint: "unsloth/Qwen3-0.6B-GGUF:Q4_0".to_owned(),
                        files: BTreeMap::from([(
                            "Qwen3-0.6B-Q4_0.gguf".to_owned(),
                            "ab".repeat(32),
                        )]),
                        revision: None,
                    },
                )]),
                approved_for: vec!["finance".to_owned()],
                thinking: None,
                sampling: None,
                thinking_sampling: None,
            },
            status: None,
        };
        let deployment = ModelDeployment {
            metadata: meta("engine-finance"),
            spec: ModelDeploymentSpec {
                node: "node-a".to_owned(),
                model: "qwen3".to_owned(),
                trusted_for: vec!["finance".to_owned()],
                engine_service: Some(ServiceRef {
                    name: "lemonade-lemonade".to_owned(),
                }),
                host_kind: None,
                slots: None,
            },
            status: None,
        };
        let node = Node {
            metadata: ObjectMeta {
                name: Some("node-a".to_owned()),
                uid: Some("uid-node-a".to_owned()),
                ..ObjectMeta::default()
            },
            status: Some(NodeStatus {
                conditions: Some(vec![NodeCondition {
                    type_: "Ready".to_owned(),
                    status: "True".to_owned(),
                    ..NodeCondition::default()
                }]),
                ..NodeStatus::default()
            }),
            ..Node::default()
        };
        let slice = EndpointSlice {
            metadata: ObjectMeta {
                labels: Some(BTreeMap::from([(
                    "kubernetes.io/service-name".to_owned(),
                    "lemonade-lemonade".to_owned(),
                )])),
                ..meta("lemonade-lemonade-abcde")
            },
            address_type: "IPv4".to_owned(),
            endpoints: Some(vec![Endpoint {
                addresses: vec!["127.0.0.1".to_owned()],
                conditions: Some(EndpointConditions {
                    ready: Some(true),
                    ..EndpointConditions::default()
                }),
                node_name: Some("node-a".to_owned()),
                ..Endpoint::default()
            }]),
            ports: Some(vec![EndpointPort {
                name: Some("http".to_owned()),
                port: Some(port.into()),
                ..EndpointPort::default()
            }]),
        };
        (alice, session, model, deployment, node, slice)
    }

    /// A gateway over `control`, and `engine`, the listener the test answers on as its engine.
    fn gateway_and_engine(
        control: Control,
        engine: std::net::TcpListener,
    ) -> (Arc<Gateway>, tokio::net::TcpListener) {
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        (gateway, tokio::net::TcpListener::from_std(engine).unwrap())
    }

    /// A request the gateway sent on `socket`, through the last chunk of its body.
    async fn received(socket: &mut tokio::net::TcpStream) -> String {
        let mut received = Vec::new();
        while !received.ends_with(b"\r\n0\r\n\r\n") {
            let mut chunk = [0u8; 4096];
            let n = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut chunk))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0, "{}", String::from_utf8_lossy(&received));
            received.extend_from_slice(&chunk[..n]);
        }
        String::from_utf8(received).unwrap()
    }

    #[tokio::test]
    async fn a_request_whose_client_leaves_before_the_engine_answers_is_ended() {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control.clone(), engine);
        let request = Request::post("/v1/chat/completions")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Full::new(Bytes::from_static(
                br#"{"model": "Qwen3-0.6B", "messages": []}"#,
            )))
            .unwrap();
        let call = tokio::spawn(gateway.handle(request));
        let (_silent, _) = engine.accept().await.unwrap();
        call.abort();
        assert!(call.await.unwrap_err().is_cancelled());
        assert_eq!(
            control
                .fail_request(&KeyHash::of(KEY), 0, None)
                .unwrap_err()
                .denial,
            Some(Denial::UnknownRequest)
        );
    }

    #[tokio::test]
    async fn a_request_that_waited_for_a_slot_goes_on_with_its_models_sampling_as_it_is_then() {
        let (control, _sessions, mut models, mut engines) = hosts(1);
        let engine = tokio::net::TcpListener::from_std(engines.remove(0)).unwrap();
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            1,
        ));
        let chat = |body: &'static str| {
            tokio::spawn(
                gateway.clone().handle(
                    Request::post("/v1/chat/completions")
                        .header(AUTHORIZATION, format!("Bearer {KEY}"))
                        .body(Full::new(Bytes::from_static(body.as_bytes())))
                        .unwrap(),
                ),
            )
        };
        let first = chat(r#"{"model": "Qwen3-0.6B", "messages": []}"#);
        let (mut running, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
            .await
            .expect("the request reached the engine")
            .unwrap();
        received(&mut running).await;
        let waiting =
            chat(r#"{"model": "Qwen3-0.6B", "messages": [], "reasoning_effort": "high"}"#);
        tokio::time::sleep(Duration::from_millis(200)).await;
        // While it waits, the operator makes the model's thinking optional, with sampling for each mode.
        let (_, _, mut model, _, _, _) = objects(0);
        model.spec.thinking = Some(Thinking::Optional);
        model.spec.thinking_sampling = Some(Sampling {
            temperature: Some(0.6),
            top_p: None,
            top_k: Some(20),
            min_p: None,
            presence_penalty: None,
        });
        put(&mut models, model);
        let answer = r#"{"model": "x", "choices": []}"#;
        running
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let response = first.await.unwrap().unwrap();
        response.into_body().collect().await.unwrap();
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
            .await
            .expect("the request reached the engine")
            .unwrap();
        let sent = received(&mut socket).await;
        assert!(
            sent.contains(r#""chat_template_kwargs":{"enable_thinking":true}"#)
                && sent.contains(r#""temperature":0.6"#)
                && sent.contains(r#""top_k":20"#),
            "{sent}"
        );
        drop(socket);
        waiting.abort();
    }

    /// Sends a chat request under `key` and returns the call, and on `engines`, which engine took
    /// it and its open socket.
    async fn chat_on(
        gateway: &Arc<Gateway>,
        engines: &[tokio::net::TcpListener],
        key: &str,
    ) -> (
        tokio::task::JoinHandle<Result<Response<Body>, Infallible>>,
        usize,
        tokio::net::TcpStream,
    ) {
        let call = tokio::spawn(
            gateway.clone().handle(
                Request::post("/v1/chat/completions")
                    .header(AUTHORIZATION, format!("Bearer {key}"))
                    .body(Full::new(Bytes::from_static(
                        br#"{"model": "Qwen3-0.6B", "messages": []}"#,
                    )))
                    .unwrap(),
            ),
        );
        let (taken, mut socket) = tokio::select! {
            accepted = engines[0].accept() => (0, accepted.unwrap().0),
            accepted = engines[1].accept() => (1, accepted.unwrap().0),
        };
        received(&mut socket).await;
        (call, taken, socket)
    }

    async fn answer(
        call: tokio::task::JoinHandle<Result<Response<Body>, Infallible>>,
        mut socket: tokio::net::TcpStream,
    ) {
        let answer = r#"{"model": "x", "choices": [{"message": {"content": "42"}}]}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.into_body().collect().await.unwrap();
    }

    #[tokio::test]
    async fn a_label_on_two_hosts_takes_the_idler_engine_and_keeps_each_session_on_its_own() {
        let (control, _sessions, _models, engines) = hosts(2);
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let engines: Vec<tokio::net::TcpListener> = engines
            .into_iter()
            .map(|e| tokio::net::TcpListener::from_std(e).unwrap())
            .collect();

        let (first, on, first_socket) = chat_on(&gateway, &engines, KEY).await;
        assert_eq!(on, 0, "with both idle, the first engine by name");
        let (second, on, second_socket) = chat_on(&gateway, &engines, OTHER_KEY).await;
        assert_eq!(on, 1, "the other engine, idle while the first works");
        answer(second, second_socket).await;
        answer(first, first_socket).await;

        let (call, on, socket) = chat_on(&gateway, &engines, OTHER_KEY).await;
        assert_eq!(on, 1, "the session's engine, though both are idle");
        answer(call, socket).await;
        let (call, on, socket) = chat_on(&gateway, &engines, KEY).await;
        assert_eq!(on, 0);
        answer(call, socket).await;
    }

    #[tokio::test]
    async fn admission_moves_on_when_the_chosen_engine_has_no_place_left() {
        let (control, _sessions, _models, _engines) = hosts(2);
        let gateway = Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        );
        let candidates = gateway
            .control
            .open_request(&KeyHash::of(KEY), None, None)
            .unwrap()
            .candidates;
        // Free slots but no waiting place left, as when another request took the last one after
        // the choice: the choice prefers it, and admission takes the other.
        gateway.engines.lock().insert(
            "engine-finance".to_owned(),
            (
                Arc::new(Semaphore::new(0)),
                Arc::new(Semaphore::new(PARALLEL)),
                PARALLEL,
            ),
        );
        gateway.engines.lock().insert(
            "engine-finance-1".to_owned(),
            (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(0)), 1),
        );
        assert_eq!(
            gateway
                .choose("uid-session", &candidates)
                .unwrap()
                .deployment,
            "engine-finance"
        );
        let Placed::Admitted {
            candidate,
            place: _held,
            ..
        } = gateway.admit("uid-session", &candidates)
        else {
            panic!("no engine admitted the request");
        };
        assert_eq!(candidate.deployment, "engine-finance-1");
        assert!(matches!(
            gateway.admit("uid-session", &candidates),
            Placed::Busy
        ));
        assert!(matches!(gateway.admit("uid-session", &[]), Placed::Nowhere));
    }

    #[test]
    fn the_sticky_map_forgets_the_least_recently_used_session_and_keeps_its_queue_bounded() {
        let mut sticky = Sticky::default();
        for session in ["a", "b", "c"] {
            sticky.remember(session.to_owned(), format!("engine-{session}"), 3);
        }
        sticky.remember("a".to_owned(), "engine-a2".to_owned(), 3);
        sticky.remember("d".to_owned(), "engine-d".to_owned(), 3);
        assert_eq!(sticky.engine("b"), None, "b was the least recently used");
        assert_eq!(sticky.engine("a").map(String::as_str), Some("engine-a2"));
        assert_eq!(sticky.engine("c").map(String::as_str), Some("engine-c"));
        for _ in 0..100 {
            sticky.remember("a".to_owned(), "engine-a".to_owned(), 3);
        }
        assert_eq!(sticky.engines.len(), 3);
        assert!(sticky.uses.len() <= 6, "{}", sticky.uses.len());
        assert_eq!(
            sticky.sessions,
            HashMap::from(["engine-a", "engine-c", "engine-d"].map(|e| (e.to_owned(), 1))),
            "each engine counts the sessions it's still the last engine of"
        );
    }

    #[tokio::test]
    async fn sessions_that_start_one_at_a_time_while_both_engines_are_idle_take_one_each() {
        let (control, _sessions, _models, engines) = hosts(2);
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let engines: Vec<tokio::net::TcpListener> = engines
            .into_iter()
            .map(|e| tokio::net::TcpListener::from_std(e).unwrap())
            .collect();
        // Both loaded, as their preloads leave them.
        gateway
            .loaded
            .lock()
            .engines
            .extend(["engine-finance".to_owned(), "engine-finance-1".to_owned()]);

        let (call, first, socket) = chat_on(&gateway, &engines, KEY).await;
        answer(call, socket).await;
        let (call, second, socket) = chat_on(&gateway, &engines, OTHER_KEY).await;
        answer(call, socket).await;
        assert_ne!(first, second, "the engine no session uses yet");
        let (call, on, socket) = chat_on(&gateway, &engines, KEY).await;
        answer(call, socket).await;
        assert_eq!(on, first, "each session keeps its own");
    }

    /// A Lemonade at `engine` that has registered engine-finance, lists the models it has loaded,
    /// loads one when asked, and answers chat; returns the loads it was asked for.
    fn lemonade(engine: tokio::net::TcpListener) -> Arc<StdMutex<Vec<String>>> {
        let asked = Arc::new(StdMutex::new(Vec::new()));
        let loaded = Arc::new(StdMutex::new(Vec::<String>::new()));
        let seen = Arc::clone(&asked);
        tokio::spawn(async move {
            loop {
                let (socket, _) = engine.accept().await.unwrap();
                let (asked, loaded) = (Arc::clone(&seen), Arc::clone(&loaded));
                let service = hyper::service::service_fn(
                    move |request: Request<hyper::body::Incoming>| {
                        let (asked, loaded) = (Arc::clone(&asked), Arc::clone(&loaded));
                        async move {
                            let path = request.uri().path().to_owned();
                            let body = request.into_body().collect().await.unwrap().to_bytes();
                            let answer = match path.as_str() {
                                "/api/v1/health" => json!({"all_models_loaded": loaded
                                .lock()
                                .unwrap()
                                .iter()
                                .map(|name| json!({"model_name": name}))
                                .collect::<Vec<_>>()}),
                                "/v1/models" => json!({"data": [{"id": "engine-finance"}]}),
                                "/api/v1/load" => {
                                    let name = serde_json::from_slice::<Value>(&body).unwrap()["model_name"]
                                    .as_str()
                                    .unwrap()
                                    .to_owned();
                                    loaded
                                        .lock()
                                        .unwrap()
                                        .push(name.trim_start_matches("user.").to_owned());
                                    asked.lock().unwrap().push(name);
                                    json!({"status": "success"})
                                }
                                _ => json!({"model": "x", "choices": []}),
                            };
                            let mut response =
                                http::Response::new(Full::new(Bytes::from(answer.to_string())));
                            response
                                .headers_mut()
                                .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                            Ok::<_, Infallible>(response)
                        }
                    },
                );
                tokio::spawn(
                    hyper::server::conn::http1::Builder::new()
                        .serve_connection(hyper_util::rt::TokioIo::new(socket), service),
                );
            }
        });
        asked
    }

    #[tokio::test]
    async fn each_ready_engine_is_loaded_once_ahead_and_an_answer_says_whether_it_waited_for_a_load()
     {
        let chat = || {
            Request::post("/v1/chat/completions")
                .header(AUTHORIZATION, format!("Bearer {KEY}"))
                .body(Full::new(Bytes::from_static(
                    br#"{"model": "Qwen3-0.6B", "messages": []}"#,
                )))
                .unwrap()
        };
        let (first, _first_sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(first, engine);
        let asked = lemonade(engine);
        let answer = gateway.clone().handle(chat()).await.unwrap();
        assert_eq!(
            answer.headers()[preload::COLD_START],
            "true",
            "none loaded yet"
        );
        let answer = gateway.clone().handle(chat()).await.unwrap();
        assert_eq!(
            answer.headers()[preload::COLD_START],
            "false",
            "loaded by its first answer"
        );

        let (second, _second_sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(second, engine);
        let asked_again = lemonade(engine);
        gateway.preload_once().await;
        for _ in 0..50 {
            if !asked_again.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        gateway.preload_once().await;
        gateway.preload_once().await;
        assert_eq!(
            *asked_again.lock().unwrap(),
            ["user.engine-finance"],
            "once"
        );
        let answer = gateway.clone().handle(chat()).await.unwrap();
        assert_eq!(answer.headers()[preload::COLD_START], "false");
        assert!(asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_engine_is_ready_once_its_lemonade_lists_it_as_registered() {
        let (control, _sessions, engine) = control();
        control.registrations([]);
        let (gateway, engine) = gateway_and_engine(control.clone(), engine);
        lemonade(engine);
        let model = Name::new("Qwen3-0.6B").unwrap();
        assert_eq!(
            control
                .open_request(&KeyHash::of(KEY), Some(&model), None)
                .unwrap_err()
                .code,
            ErrorCode::NotReady
        );
        gateway.preload_once().await;
        assert_eq!(
            control
                .open_request(&KeyHash::of(KEY), Some(&model), None)
                .unwrap()
                .unready,
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn a_new_session_takes_the_idler_engine_and_a_loaded_one_only_among_equals() {
        let (control, _sessions, _models, engines) = hosts(2);
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let engines: Vec<tokio::net::TcpListener> = engines
            .into_iter()
            .map(|e| tokio::net::TcpListener::from_std(e).unwrap())
            .collect();
        let candidates = gateway
            .control
            .open_request(&KeyHash::of(KEY), None, None)
            .unwrap()
            .candidates;
        let chosen = |gateway: &Gateway, session: &str| {
            gateway.choose(session, &candidates).unwrap().deployment
        };
        gateway
            .loaded
            .lock()
            .engines
            .insert("engine-finance-1".to_owned());
        assert_eq!(
            chosen(&gateway, "uid-new"),
            "engine-finance-1",
            "both idle: the loaded one, over the first by name"
        );
        // Another session's request, on the loaded engine, holds one of its slots.
        let (call, on, socket) = chat_on(&gateway, &engines, OTHER_KEY).await;
        assert_eq!(on, 1);
        assert_eq!(
            chosen(&gateway, "uid-new"),
            "engine-finance",
            "the idler engine, though it must load, over sharing a loaded one's host"
        );
        gateway.remember("uid-stuck".to_owned(), "engine-finance".to_owned());
        answer(call, socket).await;
        assert_eq!(
            chosen(&gateway, "uid-stuck"),
            "engine-finance",
            "a session's own engine with a free slot, over a loaded one"
        );
    }

    #[tokio::test]
    async fn a_session_leaves_its_engine_for_a_free_slot_elsewhere_or_when_it_admits_no_more() {
        let (control, _sessions, _models, _engines) = hosts(2);
        let gateway = Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        );
        let candidates = gateway
            .control
            .open_request(&KeyHash::of(KEY), None, None)
            .unwrap()
            .candidates;
        let session = "uid-session";
        let room = |running, waiting| {
            (
                Arc::new(Semaphore::new(running + waiting)),
                Arc::new(Semaphore::new(running)),
                PARALLEL,
            )
        };
        let chosen = |gateway: &Gateway| gateway.choose(session, &candidates).unwrap().deployment;

        gateway.remember(session.to_owned(), "engine-finance-1".to_owned());
        gateway
            .engines
            .lock()
            .insert("engine-finance-1".to_owned(), room(1, 1));
        assert_eq!(
            chosen(&gateway),
            "engine-finance-1",
            "its cache outweighs more free slots elsewhere"
        );
        gateway
            .engines
            .lock()
            .insert("engine-finance-1".to_owned(), room(0, 1));
        assert_eq!(
            chosen(&gateway),
            "engine-finance",
            "a free slot elsewhere outweighs waiting for its cache"
        );
        gateway
            .engines
            .lock()
            .insert("engine-finance".to_owned(), room(0, 2));
        assert_eq!(
            chosen(&gateway),
            "engine-finance-1",
            "with no free slot anywhere, it waits with its cache"
        );
        gateway
            .engines
            .lock()
            .insert("engine-finance-1".to_owned(), room(0, 0));
        assert_eq!(chosen(&gateway), "engine-finance", "it admits no more");
        gateway
            .engines
            .lock()
            .insert("engine-finance".to_owned(), room(0, 0));
        assert_eq!(
            chosen(&gateway),
            "engine-finance",
            "with every engine full, one still takes it, and refuses it as busy"
        );
    }

    /// Sends a speech request, and returns the call and the engine's socket once the engine has
    /// read it.
    async fn speak(
        gateway: &Arc<Gateway>,
        engine: &tokio::net::TcpListener,
    ) -> (
        tokio::task::JoinHandle<Result<Response<Body>, Infallible>>,
        tokio::net::TcpStream,
    ) {
        let call = tokio::spawn(
            gateway.clone().handle(
                Request::post("/v1/audio/speech")
                    .header(AUTHORIZATION, format!("Bearer {KEY}"))
                    .header(CONTENT_TYPE, "application/json")
                    .body(Full::new(Bytes::from_static(
                        br#"{"model": "Qwen3-0.6B", "input": "hi", "response_format": "wav"}"#,
                    )))
                    .unwrap(),
            ),
        );
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        (call, socket)
    }

    /// Answers on `socket` with `length` bytes of `answer_type`, written as they're read; returns
    /// the bytes.
    fn answer_with(mut socket: tokio::net::TcpStream, answer_type: &str, length: usize) -> Bytes {
        let sent: Bytes = (0..=250u8).cycle().take(length).collect();
        let written = sent.clone();
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: {answer_type}\r\ncontent-length: {length}\r\n\r\n"
        );
        tokio::spawn(async move {
            socket.write_all(head.as_bytes()).await?;
            socket.write_all(&written).await
        });
        sent
    }

    #[tokio::test]
    async fn audio_past_the_largest_json_answer_goes_on_whole_and_json_that_long_is_refused() {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control.clone(), engine);
        let (call, socket) = speak(&gateway, &engine).await;
        let sent = answer_with(socket, "audio/wav", MAX_ANSWER + (1 << 20));
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CONTENT_TYPE], "audio/wav");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(body == sent, "{} bytes of {}", body.len(), sent.len());
        assert_eq!(
            control
                .fail_request(&KeyHash::of(KEY), 0, None)
                .unwrap_err()
                .denial,
            Some(Denial::UnknownRequest),
            "completed at its end"
        );
        let (call, socket) = speak(&gateway, &engine).await;
        answer_with(socket, "application/json", MAX_ANSWER + 1);
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(
            String::from_utf8_lossy(&body).contains("engine_answer_truncated"),
            "{body:?}"
        );
    }

    #[tokio::test]
    async fn audio_whose_request_no_longer_passes_at_its_end_is_cut_there() {
        let (control, mut sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let (call, socket) = speak(&gateway, &engine).await;
        sessions.apply_watcher_event(&watcher::Event::Delete(objects(0).1));
        answer_with(socket, "audio/wav", 1024);
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body();
        let mut passed = 0;
        let cut = loop {
            match body.frame().await {
                Some(Ok(frame)) => passed += frame.into_data().map_or(0, |data| data.len()),
                Some(Err(_)) => break true,
                None => break false,
            }
        };
        assert!(cut, "the answer ended whole");
        assert!(passed < 1024, "its last bytes are held back: {passed}");
    }

    #[tokio::test]
    async fn an_answer_whose_request_no_longer_passes_at_its_end_is_withheld() {
        let (control, mut sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let request = Request::post("/v1/chat/completions")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Full::new(Bytes::from_static(
                br#"{"model": "Qwen3-0.6B", "messages": []}"#,
            )))
            .unwrap();
        let call = tokio::spawn(gateway.handle(request));
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        sessions.apply_watcher_event(&watcher::Event::Delete(objects(0).1));
        let answer =
            r#"{"model": "user.engine-finance", "choices": [{"message": {"content": "42"}}]}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(!String::from_utf8_lossy(&body).contains("42"), "{body:?}");
    }

    #[test]
    fn the_audit_says_whether_an_answer_ending_after_its_keys_close_was_delivered_or_withheld() {
        let logged = Captured::default();
        let seen = logged.clone();
        let _logging = log_json(move || seen.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            for streamed in [true, false] {
                let (control, mut sessions, engine) = control();
                let (gateway, engine) = gateway_and_engine(control, engine);
                let body: &'static [u8] = if streamed {
                    br#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#
                } else {
                    br#"{"model": "Qwen3-0.6B", "messages": []}"#
                };
                let call = tokio::spawn(
                    gateway.handle(
                        Request::post("/v1/chat/completions")
                            .header(AUTHORIZATION, format!("Bearer {KEY}"))
                            .body(Full::new(Bytes::from_static(body)))
                            .unwrap(),
                    ),
                );
                let (mut socket, _) = engine.accept().await.unwrap();
                received(&mut socket).await;
                sessions.apply_watcher_event(&watcher::Event::Delete(objects(0).1));
                let (media, answer) = if streamed {
                    (
                        "text/event-stream",
                        "data: {\"choices\": [{\"delta\": {\"content\": \"lighthouse\"}}]}\n\ndata: [DONE]\n\n",
                    )
                } else {
                    (
                        "application/json",
                        r#"{"model": "x", "choices": [{"message": {"content": "lighthouse"}}]}"#,
                    )
                };
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: {media}\r\ncontent-length: {}\r\n\r\n{answer}",
                            answer.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                let response = call.await.unwrap().unwrap();
                let read = response.into_body().collect().await.unwrap().to_bytes();
                assert_eq!(
                    String::from_utf8_lossy(&read).contains("lighthouse"),
                    streamed,
                    "{read:?}"
                );
            }
        });
        let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
        let completed: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|line| line["fields"]["l8s.action"] == "request_completed")
            .collect();
        assert_eq!(completed.len(), 2, "{text}");
        for (line, answer) in completed.iter().zip(["delivered", "withheld"]) {
            let fields = &line["fields"];
            assert_eq!(fields["l8s.decision"], "forbid", "{line}");
            assert_eq!(fields["l8s.reason"], "session_closed", "{line}");
            assert_eq!(fields["l8s.answer"], answer, "{line}");
        }
        assert!(!text.contains("lighthouse"), "{text}");
    }

    #[tokio::test]
    async fn an_answer_the_gateway_cant_read_to_strip_ends_as_an_engine_failure_never_relayed() {
        let timings = r#""timings":{"cache_n":2092,"prompt_n":1,"prompt_ms":17.0}"#;
        for streamed in [false, true] {
            let (control, _sessions, engine) = control();
            let (gateway, engine) = gateway_and_engine(control, engine);
            let call = tokio::spawn(gateway.handle(chat(KEY, "/v1/chat/completions", CHAT)));
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            let duplicated = format!(r#"{{"model":"x","model":"y","choices":[],{timings}}}"#);
            let (media, answer) = if streamed {
                (
                    "text/event-stream",
                    format!(
                        "data: {{\"model\":\"x\",\"choices\":[]}}\n\ndata: {duplicated}\n\ndata: [DONE]\n\n"
                    ),
                )
            } else {
                ("application/json", duplicated)
            };
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: {media}\r\ncontent-length: {}\r\n\r\n{answer}",
                        answer.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let response = call.await.unwrap().unwrap();
            let mut body = response.into_body();
            let (mut given, mut failed) = (Vec::new(), false);
            while let Some(frame) = body.frame().await {
                match frame {
                    Ok(frame) => given.extend_from_slice(&frame.into_data().unwrap_or_default()),
                    Err(_) => failed = true,
                }
            }
            let given = String::from_utf8(given).unwrap();
            assert!(!given.contains("cache_n"), "streamed {streamed}: {given}");
            if streamed {
                assert!(failed, "the stream ends as cut: {given}");
            } else {
                let refusal: Value = serde_json::from_str(&given).unwrap();
                assert_eq!(refusal["error"]["code"], "engine_answer_unreadable");
            }
        }
    }

    #[tokio::test]
    async fn no_route_tells_its_client_how_much_of_the_prompt_was_cached_streamed_or_not() {
        let timings = r#""timings":{"cache_n":2092,"prompt_n":1,"prompt_ms":17.0,"predicted_n":3,"predicted_ms":30.1}"#;
        let progress =
            r#""prompt_progress":{"total":2093,"cache":2092,"processed":2093,"time_ms":17}"#;
        let chat_usage = r#""usage":{"completion_tokens":3,"prompt_tokens":2093,"total_tokens":2096,"prompt_tokens_details":{"cached_tokens":2092}}"#;
        let responses_usage = r#""usage":{"input_tokens":2093,"output_tokens":3,"total_tokens":2096,"input_tokens_details":{"cached_tokens":2092}}"#;
        let messages_usage =
            r#""usage":{"cache_read_input_tokens":2092,"input_tokens":1,"output_tokens":3}"#;
        let answers = [
            (
                "/v1/chat/completions",
                false,
                format!(
                    r#"{{"model":"x","choices":[{{"message":{{"content":"hi"}}}}],{chat_usage},{timings}}}"#
                ),
            ),
            (
                "/v1/chat/completions",
                true,
                format!(
                    "data: {{\"model\":\"x\",\"choices\":[],{progress}}}\n\ndata: {{\"model\":\"x\",\"choices\":[{{\"delta\":{{\"content\":\"hi\"}}}}],{timings}}}\n\ndata: {{\"model\":\"x\",\"choices\":[],{chat_usage},{timings}}}\n\ndata: [DONE]\n\n"
                ),
            ),
            (
                "/v1/responses",
                false,
                format!(
                    r#"{{"id":"resp_1","object":"response","model":"x","output":[],{responses_usage}}}"#
                ),
            ),
            (
                "/v1/responses",
                true,
                format!(
                    "event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_1\",\"model\":\"x\",\"output\":[],{responses_usage}}},{timings}}}\n\n"
                ),
            ),
            (
                "/v1/messages",
                false,
                format!(
                    r#"{{"id":"msg_1","type":"message","content":[],"model":"x",{messages_usage},{timings}}}"#
                ),
            ),
            (
                "/v1/messages",
                true,
                format!(
                    "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_1\",\"model\":\"x\",{messages_usage}}}}}\n\nevent: message_delta\ndata: {{\"type\":\"message_delta\",\"usage\":{{\"output_tokens\":3}},{timings}}}\n\nevent: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
                ),
            ),
        ];
        for (path, streamed, answer) in answers {
            let (control, _sessions, engine) = control();
            let (gateway, engine) = gateway_and_engine(control, engine);
            let body: &'static str = if path == "/v1/responses" {
                r#"{"model": "Qwen3-0.6B", "input": "hi"}"#
            } else {
                CHAT
            };
            let call = tokio::spawn(gateway.handle(chat(KEY, path, body)));
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            let media = if streamed {
                "text/event-stream"
            } else {
                "application/json"
            };
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: {media}\r\ncontent-length: {}\r\n\r\n{answer}",
                        answer.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let response = call.await.unwrap().unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let given = response.into_body().collect().await.unwrap().to_bytes();
            let given = String::from_utf8(given.to_vec()).unwrap();
            for told in [
                "cached_tokens",
                "cache_read_input_tokens",
                "timings",
                "cache_n",
                "prompt_progress",
                "2092",
            ] {
                assert!(
                    !given.contains(told),
                    "{path}, streamed {streamed}: {given}"
                );
            }
            assert!(given.contains("Qwen3-0.6B"), "{given}");
            if path == "/v1/messages" {
                assert!(given.contains(r#""input_tokens":2093"#), "{given}");
            }
        }
    }

    #[test]
    fn an_engine_failure_with_no_json_body_gets_the_gateways_own_with_its_status_and_ends_as_failed()
     {
        let logged = Captured::default();
        let seen = logged.clone();
        let _logging = log_json(move || seen.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut at = 0;
        runtime.block_on(async {
            for (answer, status) in [
                (
                    "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\n\r\n",
                    StatusCode::INTERNAL_SERVER_ERROR,
                ),
                (
                    "HTTP/1.1 503 Service Unavailable\r\ncontent-type: text/plain\r\ncontent-length: 7\r\n\r\nloading",
                    StatusCode::SERVICE_UNAVAILABLE,
                ),
            ] {
                let (control, _sessions, engine) = control();
                let (gateway, engine) = gateway_and_engine(control, engine);
                let call =
                    tokio::spawn(gateway.handle(chat(KEY, "/v1/chat/completions", CHAT)));
                let (mut socket, _) = engine.accept().await.unwrap();
                received(&mut socket).await;
                socket.write_all(answer.as_bytes()).await.unwrap();
                let response = call.await.unwrap().unwrap();
                assert_eq!(response.status(), status);
                assert_eq!(
                    response.headers()[CONTENT_TYPE],
                    "application/json",
                    "{status}"
                );
                assert_eq!(
                    response.headers().contains_key(RETRY_AFTER),
                    status == StatusCode::SERVICE_UNAVAILABLE,
                    "{status}"
                );
                let body = response.into_body().collect().await.unwrap().to_bytes();
                let refusal: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(refusal["error"]["code"], "engine_error", "{refusal}");
                assert!(
                    refusal["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains(&status.as_u16().to_string()),
                    "{refusal}"
                );
                let text = logged.0.lock().unwrap().clone();
                let lines: Vec<Value> = String::from_utf8_lossy(&text[at..])
                    .lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .filter(|line| line["target"] == "audit")
                    .collect();
                at = text.len();
                let actions: Vec<&Value> = lines.iter().map(|l| &l["fields"]["l8s.action"]).collect();
                assert_eq!(
                    actions,
                    ["request_opened", "granted", "request_failed"],
                    "{status}: {lines:?}"
                );
                assert!(
                    lines.iter().all(|l| l["fields"]["l8s.decision"] != "forbid"),
                    "{lines:?}"
                );
            }
            // A success that isn't JSON, as audio is, still goes on as it came.
            let (control, _sessions, engine) = control();
            let (gateway, engine) = gateway_and_engine(control, engine);
            let call = tokio::spawn(gateway.handle(chat(KEY, "/v1/audio/speech", r#"{"model": "Qwen3-0.6B", "input": "hi"}"#)));
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: audio/wav\r\ncontent-length: 4\r\n\r\nRIFF")
                .await
                .unwrap();
            let response = call.await.unwrap().unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(body, Bytes::from_static(b"RIFF"));
        });
    }

    #[test]
    fn no_prompt_or_answer_reaches_the_gateways_log_at_any_level() {
        let logged = Captured::default();
        let seen = logged.clone();
        let second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .json()
                .with_max_level(tracing::Level::TRACE)
                .with_writer(move || seen.clone())
                .finish(),
        );
        tracing::callsite::rebuild_interest_cache();
        let canary = format!("canary-{}", std::process::id());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let json_answer = format!(
                r#"{{"model":"x","choices":[{{"message":{{"role":"assistant","content":"{canary}"}}}}]}}"#
            );
            let answers = [
                ("application/json", json_answer),
                (
                    "text/event-stream",
                    format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{canary}\"}}}}]}}\n\ndata: [DONE]\n\n"
                    ),
                ),
                ("text/plain", canary.clone()),
                (
                    "application/json",
                    format!(r#"{{"model":"x","model":"y","choices":[],"note":"{canary}"}}"#),
                ),
            ];
            let statuses = ["200 OK", "200 OK", "500 Internal Server Error", "200 OK"];
            for ((media, answer), status) in answers.into_iter().zip(statuses) {
                let (control, _sessions, engine) = control();
                let (gateway, engine) = gateway_and_engine(control, engine);
                let body = format!(
                    r#"{{"model": "Qwen3-0.6B", "messages": [{{"role": "user", "content": "{canary}"}}]}}"#
                );
                let call = tokio::spawn(gateway.handle(sized(KEY, body)));
                let (mut socket, _) =
                    tokio::time::timeout(Duration::from_secs(5), engine.accept())
                        .await
                        .expect("the request reached the engine")
                        .unwrap();
                received(&mut socket).await;
                let reply = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: {media}\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
                let response = call.await.unwrap().unwrap();
                _ = response.into_body().collect().await;
            }
            // Refused before the engine: a field the operator sets, and a message or a Responses
            // tool llama-server would log whole.
            let (control, _sessions, engine) = control();
            let (gateway, _engine) = gateway_and_engine(control, engine);
            let chat = "/v1/chat/completions";
            for (path, body, code) in [
                (
                    chat,
                    format!(r#"{{"model": "Qwen3-0.6B", "messages": [], "id_slot": "{canary}"}}"#),
                    "operator_field",
                ),
                (
                    chat,
                    format!(r#"{{"model": "Qwen3-0.6B", "messages": [{{"content": "{canary}"}}]}}"#),
                    "invalid_body",
                ),
                (
                    "/v1/responses",
                    format!(
                        r#"{{"model": "Qwen3-0.6B", "input": "hi", "tools": [{{"type": "function", "name": 1, "description": "{canary}"}}]}}"#
                    ),
                    "invalid_body",
                ),
            ] {
                let request = Request::post(path)
                    .header(AUTHORIZATION, format!("Bearer {KEY}"))
                    .body(Full::new(Bytes::from(body)))
                    .unwrap();
                let response =
                    tokio::time::timeout(Duration::from_secs(5), gateway.clone().handle(request))
                        .await
                        .unwrap_or_else(|_| panic!("{code}: the gateway didn't refuse at once"))
                        .unwrap();
                assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{code}");
                assert_eq!(refusal_code(response).await, code);
            }
        });
        drop(guard);
        drop(second);
        let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains("request_completed"), "{text}");
        assert!(text.contains("request_refused"), "{text}");
        let leaked: Vec<&str> = text.lines().filter(|l| l.contains(&canary)).collect();
        assert!(leaked.is_empty(), "{leaked:?}");
    }

    #[tokio::test]
    async fn a_request_after_a_streamed_answer_reaches_the_engine_on_a_new_connection() {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        // As Lemonade does, it answers each connection's first request, then closes it at the next.
        let lemonade = tokio::spawn(async move {
            loop {
                let (mut socket, _) = engine.accept().await.unwrap();
                received(&mut socket).await;
                let answer = "data: [DONE]\n\n";
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nconnection: keep-alive\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{answer}\r\n0\r\n\r\n",
                            answer.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                let mut next = [0u8; 4096];
                let _ = socket.read(&mut next).await;
            }
        });
        for _ in 0..2 {
            let request = Request::post("/v1/chat/completions")
                .header(AUTHORIZATION, format!("Bearer {KEY}"))
                .body(Full::new(Bytes::from_static(
                    br#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#,
                )))
                .unwrap();
            let response = gateway.clone().handle(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(body, "data: [DONE]\n\n");
        }
        lemonade.abort();
    }

    #[tokio::test]
    async fn a_messages_stream_with_its_length_set_goes_on_unsized_with_its_pings() {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let answer = "event: message_start\ndata: {\"type\":\"message_start\"}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let lemonade = tokio::spawn(async move {
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n",
                answer.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            // A prefill longer than a ping's interval.
            tokio::time::sleep(PING_EVERY + Duration::from_millis(300)).await;
            socket.write_all(answer.as_bytes()).await.unwrap();
            socket
        });
        let request = Request::post("/v1/messages")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Full::new(Bytes::from_static(
                br#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#,
            )))
            .unwrap();
        let response = gateway.handle(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(http_body::Body::size_hint(response.body()).exact(), None);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, [PING, answer.as_bytes()].concat());
        drop(lemonade.await.unwrap());
    }

    #[tokio::test]
    async fn every_streamed_answer_names_only_the_model_the_client_asked_for() {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let gguf = "/var/lib/lemonade/.cache/huggingface/hub/models--unsloth--Qwen3-0.6B-GGUF/snapshots/1/Qwen3-0.6B-Q4_0.gguf";
        for (path, answer) in [
            (
                "/v1/chat/completions",
                format!(
                    "data: {{\"object\":\"chat.completion.chunk\",\"model\":\"{gguf}\",\"system_fingerprint\":\"b1-abc\",\"choices\":[{{\"delta\":{{\"content\":\"42\"}}}}]}}\n\ndata: [DONE]\n\n"
                ),
            ),
            (
                "/v1/messages",
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"user.engine-finance\",\"content\":[]}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_owned(),
            ),
            (
                "/v1/responses",
                format!(
                    "event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_1\",\"object\":\"response\",\"status\":\"completed\",\"model\":\"{gguf}\",\"output\":[]}}}}\n\ndata: [DONE]\n\n"
                ),
            ),
        ] {
            let call = tokio::spawn(
                gateway.clone().handle(
                    Request::post(path)
                        .header(AUTHORIZATION, format!("Bearer {KEY}"))
                        .body(Full::new(Bytes::from_static(
                            br#"{"model": "Qwen3-0.6B", "input": "hi", "messages": [], "stream": true}"#,
                        )))
                        .unwrap(),
                ),
            );
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
                .await
                .unwrap();
            // Split inside the model's name, as an engine's writes may be.
            let (first, second) = answer.split_at(answer.find("\"model\"").unwrap() + 12);
            for part in [first, second] {
                socket
                    .write_all(format!("{:x}\r\n{part}\r\n", part.len()).as_bytes())
                    .await
                    .unwrap();
            }
            socket.write_all(b"0\r\n\r\n").await.unwrap();
            let response = call.await.unwrap().unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let expected = answer
                .replace(gguf, "Qwen3-0.6B")
                .replace("user.engine-finance", "Qwen3-0.6B");
            assert_eq!(String::from_utf8_lossy(&body), expected, "{path}");
        }
    }

    #[tokio::test]
    async fn a_streamed_answer_its_engine_ends_cleanly_before_its_last_event_reaches_its_client_cut()
     {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        for (path, event) in [
            (
                "/v1/chat/completions",
                "data: {\"choices\":[{\"delta\":{\"content\":\"4\"}}]}\n\n",
            ),
            (
                "/v1/messages",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"4\"}}\n\n",
            ),
            (
                "/v1/responses",
                "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"4\"}\n\n",
            ),
        ] {
            let call = tokio::spawn(
                gateway.clone().handle(
                    Request::post(path)
                        .header(AUTHORIZATION, format!("Bearer {KEY}"))
                        .body(Full::new(Bytes::from_static(
                            br#"{"model": "Qwen3-0.6B", "input": "hi", "messages": [], "stream": true}"#,
                        )))
                        .unwrap(),
                ),
            );
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{event}\r\n0\r\n\r\n",
                        event.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let response = call.await.unwrap().unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let mut body = response.into_body();
            let mut passed = Vec::new();
            let mut cut = false;
            while let Some(frame) = body.frame().await {
                let Ok(frame) = frame else {
                    cut = true;
                    break;
                };
                passed.extend_from_slice(&frame.into_data().unwrap());
            }
            let passed =
                String::from_utf8_lossy(&passed).replace(std::str::from_utf8(PING).unwrap(), "");
            assert_eq!(passed, event, "{path}");
            assert!(cut, "{path}: the answer ended as if whole");
        }
    }

    #[tokio::test]
    async fn a_messages_request_keyed_by_x_api_key_reaches_its_engine_as_it_came() {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let body = json!({
            "model": "Qwen3-0.6B",
            "max_tokens": 32,
            "metadata": {"user_id": "alice"},
            "system": [{"type": "text", "text": "Be brief.", "cache_control": {"type": "ephemeral"}}],
            "messages": [{"role": "user", "content": "What is 7 times 6?"}]
        });
        let request = |path: &str| {
            Request::post(path)
                .header("x-api-key", KEY)
                .header(
                    label::HEADER,
                    r#"{"version":1,"confidentiality":[],"integrity":"untrusted"}"#,
                )
                .body(Full::new(Bytes::from(body.to_string())))
                .unwrap()
        };
        let models = gateway
            .clone()
            .handle(
                Request::get("/v1/models")
                    .header("x-api-key", KEY)
                    .body(Empty::<Bytes>::new())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(models.status(), StatusCode::OK);
        let call = tokio::spawn(gateway.handle(request("/v1/messages")));
        let (mut socket, _) = engine.accept().await.unwrap();
        let text = received(&mut socket).await;
        assert!(text.starts_with("POST /v1/messages HTTP/1.1"), "{text}");
        let head = &text[..text.find("\r\n\r\n").unwrap()];
        let headers: BTreeMap<String, &str> = head
            .lines()
            .skip(1)
            .map(|line| {
                let (name, value) = line.split_once(':').unwrap();
                (name.to_ascii_lowercase(), value.trim())
            })
            .collect();
        assert_eq!(
            headers.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "accept",
                "authorization",
                "content-type",
                "host",
                "transfer-encoding"
            ],
            "{head}"
        );
        assert_eq!(headers["authorization"], "Bearer lemonade-key");
        let (start, end) = (text.find('{').unwrap(), text.rfind('}').unwrap());
        let sent: Value = serde_json::from_str(&text[start..=end]).unwrap();
        let mut expected = body.clone();
        expected["model"] = json!("user.engine-finance");
        assert_eq!(sent, expected);
        let answer = r#"{"type": "message", "model": "user.engine-finance", "content": [{"type": "text", "text": "42"}]}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nl8s-label: {{\"forged\":1}}\r\nset-cookie: session=engine\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let labels: Vec<Value> = response
            .headers()
            .get_all(label::HEADER)
            .iter()
            .map(|value| serde_json::from_slice(value.as_bytes()).unwrap())
            .collect();
        assert_eq!(
            labels,
            [json!({"version": 1, "confidentiality": ["finance"], "integrity": "untrusted"})]
        );
        assert!(!response.headers().contains_key(SET_COOKIE));
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let answer: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(answer["model"], "Qwen3-0.6B");
        assert_eq!(answer["content"][0]["text"], "42");
    }

    #[tokio::test]
    async fn the_other_engines_routes_reach_the_engine_and_answer_as_it_does() {
        let (control, _sessions, mut models, mut engines) = hosts(1);
        // A model whose thinking is optional, whose sampling only chat and Responses bodies take.
        let (_, _, mut model, _, _, _) = objects(0);
        model.spec.thinking = Some(Thinking::Optional);
        put(&mut models, model);
        let (gateway, engine) = gateway_and_engine(control, engines.remove(0));
        let form = "--b0\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nQwen3-0.6B\r\n--b0\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\n\r\nRIFF\r\n--b0--\r\n";
        let audio: &[u8] = b"\x00\x01\xff{\"model\"";
        for (path, content_type, body, sent, answer_type, answer, given) in [
            (
                "/v1/embeddings",
                "application/json",
                r#"{"model": "Qwen3-0.6B", "input": ["a"]}"#.as_bytes(),
                r#"{"model":"user.engine-finance","input":["a"]}"#.as_bytes(),
                "application/json",
                r#"{"object":"list","model":"user.engine-finance","data":[]}"#.as_bytes(),
                r#"{"object":"list","model":"Qwen3-0.6B","data":[]}"#.as_bytes(),
            ),
            (
                "/v1/audio/transcriptions",
                "multipart/form-data; boundary=b0",
                form.as_bytes(),
                b"--b0\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nuser.engine-finance\r\n--b0\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: application/octet-stream\r\n\r\nRIFF\r\n--b0--\r\n",
                "application/json",
                br#"{"text":"hi"}"#,
                br#"{"text":"hi"}"#,
            ),
            (
                "/v1/audio/transcriptions",
                "multipart/form-data; boundary=b0",
                form.as_bytes(),
                b"--b0\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nuser.engine-finance\r\n--b0\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: application/octet-stream\r\n\r\nRIFF\r\n--b0--\r\n",
                "text/plain",
                br#"{"model": "user.engine-finance", "text": "a transcript that reads as JSON"}"#,
                br#"{"model": "user.engine-finance", "text": "a transcript that reads as JSON"}"#,
            ),
            (
                "/v1/audio/speech",
                "application/json",
                br#"{"model": "Qwen3-0.6B", "input": "hi", "response_format": "pcm"}"#,
                br#"{"model":"user.engine-finance","input":"hi","response_format":"pcm"}"#,
                "audio/l16;rate=24000",
                audio,
                audio,
            ),
        ] {
            let call = tokio::spawn(
                gateway.clone().handle(
                    Request::post(path)
                        .header(AUTHORIZATION, format!("Bearer {KEY}"))
                        .header(CONTENT_TYPE, content_type)
                        .body(Full::new(Bytes::copy_from_slice(body)))
                        .unwrap(),
                ),
            );
            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept()).await.expect("the request reached the engine").unwrap();
            let text = received(&mut socket).await;
            assert!(text.starts_with(&format!("POST {path} HTTP/1.1")), "{text}");
            assert!(
                text.to_lowercase()
                    .contains(&format!("content-type: {content_type}\r\n")),
                "{text}"
            );
            let (_, chunked) = text.split_once("\r\n\r\n").unwrap();
            let (size, rest) = chunked.split_once("\r\n").unwrap();
            let size = usize::from_str_radix(size, 16).unwrap();
            assert_eq!(&rest.as_bytes()[..size], sent, "{path}");
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: {answer_type}\r\ncontent-length: {}\r\n\r\n",
                        answer.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            socket.write_all(answer).await.unwrap();
            let response = call.await.unwrap().unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(response.headers()[CONTENT_TYPE], answer_type, "{path}");
            assert!(response.headers().contains_key(label::HEADER), "{path}");
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(body, given, "{path}");
        }
    }

    #[tokio::test]
    async fn a_path_not_served_or_a_method_its_route_doesnt_take_is_refused() {
        let gateway = Arc::new(Gateway::new(
            control().0,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        for (method, path, status, code, allowed) in [
            (
                Method::GET,
                "/v1/embeddings",
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                Some("POST"),
            ),
            (
                Method::DELETE,
                "/v1/models",
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                Some("GET"),
            ),
            (
                Method::GET,
                "/v1/audio/speech",
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                Some("POST"),
            ),
            (
                Method::GET,
                "/mcp",
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                Some("POST, DELETE"),
            ),
            (
                Method::POST,
                "/v1/completions",
                StatusCode::NOT_FOUND,
                "route_not_served",
                None,
            ),
            (
                Method::POST,
                "/v1/images/edits",
                StatusCode::NOT_FOUND,
                "route_not_served",
                None,
            ),
        ] {
            let request = Request::builder()
                .method(method.clone())
                .uri(path)
                .header(AUTHORIZATION, format!("Bearer {KEY}"))
                .body(Empty::<Bytes>::new())
                .unwrap();
            let response = gateway.clone().handle(request).await.unwrap();
            assert_eq!(response.status(), status, "{method} {path}");
            assert_eq!(
                response.headers().get(ALLOW).map(|v| v.to_str().unwrap()),
                allowed,
                "{method} {path}"
            );
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let refused: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(refused["error"]["code"], code, "{method} {path}");
            if status == StatusCode::NOT_FOUND {
                let message = refused["error"]["message"].as_str().unwrap();
                assert!(
                    PATHS.iter().all(|(served, _)| message.contains(served)),
                    "{message}"
                );
                assert!(
                    message.ends_with(
                        ", and /v1/models/{id}, each /v1 route but /v1/messages also under /api/v1"
                    ),
                    "{message}"
                );
            }
        }
    }

    #[tokio::test]
    async fn each_route_lemonade_serves_under_api_v1_answers_there_as_under_v1() {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let send = |method: Method, path: &str, body: &'static str| {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .header(AUTHORIZATION, format!("Bearer {KEY}"))
                .body(Full::new(Bytes::from_static(body.as_bytes())))
                .unwrap();
            gateway.clone().handle(request)
        };
        // Each refusal under /api/v1 is its /v1 twin's, in status, code, and allowed methods.
        let operator = r#"{"model": "Qwen3-0.6B", "messages": [], "input": "hi", "id_slot": 0}"#;
        for (method, route, body) in [
            (Method::POST, "/v1/chat/completions", operator),
            (Method::POST, "/v1/responses", operator),
            (Method::POST, "/v1/embeddings", operator),
            (Method::POST, "/v1/rerank", operator),
            (Method::POST, "/v1/audio/speech", operator),
            (Method::POST, "/v1/images/generations", operator),
            (Method::POST, "/v1/audio/transcriptions", ""),
            (Method::GET, "/v1/chat/completions", ""),
            (Method::DELETE, "/v1/models", ""),
            (Method::POST, "/v1/models/Qwen3-0.6B", ""),
            (Method::GET, "/v1/models/Other", ""),
        ] {
            let mut answers = Vec::new();
            for path in [route.to_owned(), format!("/api{route}")] {
                let response = send(method.clone(), &path, body).await.unwrap();
                let status = response.status();
                let allowed = response.headers().get(ALLOW).cloned();
                let code = refusal_code(response).await;
                answers.push((status, allowed, code));
            }
            assert_eq!(answers[0], answers[1], "{method} {route}");
        }
        // What Lemonade itself serves only under /v1, and what the gateway doesn't serve at all,
        // isn't served under any other prefix.
        for path in [
            "/api/v1/messages",
            "/api/v1/pull",
            "/api/v1/load",
            "/api/v1/mcp",
            "/api/mcp",
            "/api/v0/chat/completions",
            "/v0/chat/completions",
            "/api/api/v1/chat/completions",
            "/api/v1/models/Qwen3-0.6B/files",
            "/v1/models/",
        ] {
            let response = send(Method::POST, path, "{}").await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
            assert_eq!(refusal_code(response).await, "route_not_served", "{path}");
        }
        // An alias reaches the engine at the route's /v1 path.
        let call = tokio::spawn(send(Method::POST, "/api/v1/chat/completions", CHAT));
        let (mut socket, _) = engine.accept().await.unwrap();
        let request = received(&mut socket).await;
        assert!(
            request.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"),
            "{request}"
        );
        answer(call, socket).await;
    }

    #[tokio::test]
    async fn one_model_is_answered_only_to_a_key_whose_label_may_use_it() {
        let (control, _engines) = world(
            &["finance"],
            &[
                ("alice", "finance", &["l8s-a"]),
                ("bob", "legal", &["l8s-b"]),
            ],
            false,
        );
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let get = |key: &str, path: &str| {
            gateway.clone().handle(
                Request::get(path)
                    .header(AUTHORIZATION, format!("Bearer {key}"))
                    .body(Empty::<Bytes>::new())
                    .unwrap(),
            )
        };
        for path in ["/v1/models/Qwen3-0.6B", "/api/v1/models/Qwen3-0.6B"] {
            let response = get("l8s-a", path).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let model: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(model["id"], "Qwen3-0.6B");
            assert_eq!(model["object"], "model");
            assert_eq!(model["owned_by"], "l8s");
        }
        // Another label's model, and one that doesn't exist, are refused alike.
        for (key, path) in [
            ("l8s-b", "/v1/models/Qwen3-0.6B"),
            ("l8s-a", "/v1/models/Qwen3-4B"),
            ("l8s-a", "/api/v1/models/qwen3"),
        ] {
            let response = get(key, path).await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{key} {path}");
            assert_eq!(
                refusal_code(response).await,
                "model_not_found",
                "{key} {path}"
            );
        }
    }

    #[tokio::test]
    async fn every_series_known_without_a_request_is_listed_at_zero_before_any() {
        for (control, engines) in [(unlisted(), false), (control().0, true)] {
            let gateway = Gateway::new(
                control,
                Some("lemonade-key".to_owned()),
                ROOMY,
                IDLE,
                PARALLEL,
            );
            // As main.rs does: the gateway doesn't start without its certificate.
            let response = gateway
                .metrics(
                    &Request::get("/metrics")
                        .body(Empty::<Bytes>::new())
                        .unwrap(),
                    Some(4_949_673_406),
                )
                .await;
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let text = String::from_utf8(body.to_vec()).unwrap();
            for sample in [
                r#"l8s_gateway_first_token_seconds_count{kind="agent"} 0"#,
                r#"l8s_gateway_first_token_seconds_count{kind="chat"} 0"#,
                r#"l8s_gateway_first_token_seconds_bucket{le="2.0",kind="chat"} 0"#,
                r#"l8s_gateway_request_duration_seconds_count{route="audio_speech"} 0"#,
            ] {
                assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
            }
            for sample in [
                r#"l8s_gateway_requests_total{route="chat_completions",tags="finance",outcome="ok"} 0"#,
                r#"l8s_gateway_requests_total{route="responses",tags="finance",outcome="ok"} 0"#,
                r#"l8s_gateway_requests_total{route="messages",tags="finance",outcome="ok"} 0"#,
                r#"l8s_gateway_requests_total{route="models",tags="finance",outcome="ok"} 0"#,
                r#"l8s_gateway_requests_total{route="mcp",tags="finance",outcome="ok"} 0"#,
                r#"l8s_gateway_requests_total{route="embeddings",tags="finance",outcome="ok"} 0"#,
                r#"l8s_gateway_requests_total{route="audio_transcriptions",tags="finance",outcome="ok"} 0"#,
                r#"l8s_gateway_requests_total{route="images_generations",tags="finance",outcome="ok"} 0"#,
                r#"l8s_gateway_tokens_total{engine="engine-finance",kind="prompt"} 0"#,
                r#"l8s_gateway_tokens_total{engine="engine-finance",kind="completion"} 0"#,
                r#"l8s_gateway_engine_requests{engine="engine-finance",state="running"} 0"#,
                r#"l8s_gateway_engine_requests{engine="engine-finance",state="waiting"} 0"#,
            ] {
                assert_eq!(
                    text.lines().any(|line| line == sample),
                    engines,
                    "{sample}\n{text}"
                );
            }
            let dashboard = include_str!("../../../deploy/chart/lemonnetes/files/dashboard.yaml");
            for queried in dashboard
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .filter(|word| engines && word.starts_with("l8s_gateway_"))
                // Known only once Prometheus has scraped the relay.
                .filter(|word| *word != "l8s_gateway_lemonade_scrape_ok")
            {
                assert!(text.contains(queried), "the dashboard queries {queried}");
            }
        }
    }

    #[tokio::test]
    async fn metrics_count_by_route_tags_outcome_and_engine_and_name_no_person_or_key() {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let call = |path: &str, key: &str, body: &'static str| {
            Request::post(path)
                .header(AUTHORIZATION, format!("Bearer {key}"))
                .body(Full::new(Bytes::from_static(body.as_bytes())))
                .unwrap()
        };
        let streamed = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"user.engine-finance\",\"content\":[],\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"42\"}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{},\"usage\":{\"output_tokens\":7}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let whole = r#"{"model": "user.engine-finance", "choices": [], "usage": {"prompt_tokens": 5, "completion_tokens": 3}}"#;
        let lemonade = tokio::spawn(async move {
            for answer in [
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{streamed}",
                    streamed.len()
                ),
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{whole}",
                    whole.len()
                ),
            ] {
                let (mut socket, _) = engine.accept().await.unwrap();
                received(&mut socket).await;
                socket.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        let agent = gateway
            .clone()
            .handle(call(
                "/v1/messages",
                KEY,
                r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true, "tools": [{"name": "ls"}]}"#,
            ))
            .await
            .unwrap();
        agent.into_body().collect().await.unwrap();
        let chat = gateway
            .clone()
            .handle(call(
                "/v1/chat/completions",
                KEY,
                r#"{"model": "Qwen3-0.6B", "messages": []}"#,
            ))
            .await
            .unwrap();
        assert_eq!(chat.status(), StatusCode::OK);
        lemonade.await.unwrap();
        for (path, key, body) in [
            ("/v1/chat/completions", "l8s-unknown", "{}"),
            (
                "/v1/chat/completions",
                KEY,
                r#"{"model": "Other", "messages": []}"#,
            ),
        ] {
            let response = gateway.clone().handle(call(path, key, body)).await.unwrap();
            assert!(!response.status().is_success(), "{body}");
        }
        let response = gateway
            .metrics(
                &Request::get("/metrics")
                    .body(Empty::<Bytes>::new())
                    .unwrap(),
                Some(4_949_673_406),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(body.to_vec()).unwrap();
        // Checked first, and never printed, so a failure below can print the text.
        let hash = String::from(KeyHash::of(KEY));
        for (what, value) in [
            ("a User's name", "alice"),
            ("a key", KEY),
            ("a key's hash", hash.as_str()),
            ("a model's name", "Qwen3"),
        ] {
            let found = text.lines().position(|line| line.contains(value));
            assert!(
                found.is_none(),
                "/metrics holds {what} on line {}",
                found.map_or(0, |n| n + 1)
            );
        }
        for sample in [
            r#"l8s_gateway_requests_total{route="messages",tags="finance",outcome="ok"} 1"#,
            r#"l8s_gateway_requests_total{route="chat_completions",tags="finance",outcome="ok"} 1"#,
            r#"l8s_gateway_requests_total{route="chat_completions",tags="",outcome="invalid_api_key"} 1"#,
            r#"l8s_gateway_requests_total{route="chat_completions",tags="finance",outcome="no_deployment_for_label"} 1"#,
            r#"l8s_gateway_tokens_total{engine="engine-finance",kind="prompt"} 17"#,
            r#"l8s_gateway_tokens_total{engine="engine-finance",kind="completion"} 10"#,
            r#"l8s_gateway_first_token_seconds_count{kind="agent"} 1"#,
            r#"l8s_gateway_first_token_seconds_count{kind="chat"} 0"#,
            r#"l8s_gateway_engine_requests{engine="engine-finance",state="running"} 0"#,
            r#"l8s_gateway_engine_requests{engine="engine-finance",state="waiting"} 0"#,
            "l8s_users 1",
            "l8s_sessions 1",
            "l8s_gateway_certificate_expiration_timestamp_seconds 4949673406",
        ] {
            assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_waits_for_a_slot_as_long_as_the_slot_wait_and_no_longer() {
        let (control, _sessions, engine) = control();
        let engine = tokio::net::TcpListener::from_std(engine).unwrap();
        let wait = Duration::from_millis(1500);
        let gateway = Arc::new(
            Gateway::new(control, Some("lemonade-key".to_owned()), ROOMY, IDLE, 1)
                .with_waits(HEADERS_TIMEOUT, wait),
        );
        let request = || {
            Request::post("/v1/chat/completions")
                .header(AUTHORIZATION, format!("Bearer {KEY}"))
                .body(Full::new(Bytes::from_static(
                    br#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#,
                )))
                .unwrap()
        };
        let end = b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n";
        // The slot's holder streams for half the wait, then past it.
        for held_past_the_wait in [false, true] {
            let holder = tokio::spawn(gateway.clone().handle(request()));
            let (mut first, _) = engine.accept().await.unwrap();
            received(&mut first).await;
            first
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
                .await
                .unwrap();
            let holder = holder.await.unwrap().unwrap();
            let streamed = tokio::spawn(holder.into_body().collect());
            let started = Instant::now();
            let second = tokio::spawn(gateway.clone().handle(request()));
            let answered = if held_past_the_wait {
                let refused = second.await.unwrap().unwrap();
                let waited = started.elapsed();
                assert_eq!(waited, wait);
                assert_eq!(refused.headers()[RETRY_AFTER], "1");
                first.write_all(end).await.unwrap();
                let (parts, body) = refused.into_parts();
                let body = body.collect().await.unwrap().to_bytes();
                let refusal: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(
                    refusal["error"]["message"],
                    "the engine serving Qwen3-0.6B at this key's label stayed full: this request waited 1 s for a slot; try again shortly"
                );
                Response::from_parts(
                    parts,
                    Full::new(body).map_err(|never| match never {}).boxed(),
                )
            } else {
                tokio::time::sleep(wait / 2).await;
                first.write_all(end).await.unwrap();
                let (mut socket, _) = engine.accept().await.unwrap();
                received(&mut socket).await;
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 14\r\n\r\ndata: [DONE]\n\n")
                    .await
                    .unwrap();
                second.await.unwrap().unwrap()
            };
            let expected = if held_past_the_wait {
                StatusCode::TOO_MANY_REQUESTS
            } else {
                StatusCode::OK
            };
            assert_eq!(answered.status(), expected);
            answered.into_body().collect().await.unwrap();
            streamed.await.unwrap().unwrap();
        }
        let response = gateway
            .metrics(
                &Request::get("/metrics")
                    .body(Empty::<Bytes>::new())
                    .unwrap(),
                None,
            )
            .await;
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(body.to_vec()).unwrap();
        // Four waits: each holder's, at once, the second's, about half the wait, and the refused one's.
        for sample in [
            r#"l8s_gateway_engine_wait_seconds_bucket{le="0.5",engine="engine-finance"} 2"#,
            r#"l8s_gateway_engine_wait_seconds_bucket{le="1.0",engine="engine-finance"} 3"#,
            r#"l8s_gateway_engine_wait_seconds_bucket{le="2.0",engine="engine-finance"} 4"#,
            r#"l8s_gateway_engine_wait_seconds_count{engine="engine-finance"} 4"#,
        ] {
            assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
        }
        let longest: f64 = text
            .lines()
            .find_map(|line| {
                line.strip_prefix(
                    r#"l8s_gateway_engine_longest_wait_seconds{engine="engine-finance"} "#,
                )
            })
            .unwrap()
            .parse()
            .unwrap();
        assert!((longest - 1.5).abs() < f64::EPSILON, "{longest}\n{text}");
    }

    #[test]
    fn an_engines_longest_wait_is_its_oldest_waiting_requests_or_the_longest_in_5_minutes() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut waits = Waits::default();
        assert_eq!(waits.longest(at(0)), Duration::ZERO);
        for began in [at(0), at(0), at(10)] {
            *waits.waiting.entry(began).or_default() += 1;
        }
        assert_eq!(waits.longest(at(20)), Duration::from_secs(20));
        waits.end(at(0), at(30));
        assert_eq!(
            waits.longest(at(40)),
            Duration::from_secs(40),
            "one still waits from 0"
        );
        waits.end(at(0), at(292));
        assert_eq!(waits.longest(at(300)), Duration::from_secs(292));
        waits.end(at(10), at(310));
        assert_eq!(waits.longest(at(320)), Duration::from_secs(300));
        assert_eq!(
            waits.longest(at(600)),
            Duration::from_secs(300),
            "ended 290 s ago"
        );
        assert_eq!(
            waits.longest(at(611)),
            Duration::ZERO,
            "ended over 5 minutes ago"
        );
        assert!(waits.waiting.is_empty() && waits.ended.is_empty());
    }

    #[tokio::test]
    async fn a_request_waiting_for_an_engines_slot_is_timed_until_it_gets_one() {
        let (control, _sessions, engine) = control();
        let engine = tokio::net::TcpListener::from_std(engine).unwrap();
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            1,
        ));
        let lemonade = tokio::spawn(async move {
            let (mut first, _) = engine.accept().await.unwrap();
            received(&mut first).await;
            first
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            first
                .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
                .await
                .unwrap();
            let (mut second, _) = engine.accept().await.unwrap();
            received(&mut second).await;
            second
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 14\r\n\r\ndata: [DONE]\n\n")
                .await
                .unwrap();
        });
        let request = || {
            Request::post("/v1/chat/completions")
                .header(AUTHORIZATION, format!("Bearer {KEY}"))
                .body(Full::new(Bytes::from_static(
                    br#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#,
                )))
                .unwrap()
        };
        let first = gateway.clone().handle(request()).await.unwrap();
        let second = tokio::spawn(gateway.clone().handle(request()));
        first.into_body().collect().await.unwrap();
        let second = second.await.unwrap().unwrap();
        second.into_body().collect().await.unwrap();
        lemonade.await.unwrap();
        let response = gateway
            .metrics(
                &Request::get("/metrics")
                    .body(Empty::<Bytes>::new())
                    .unwrap(),
                None,
            )
            .await;
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(body.to_vec()).unwrap();
        for sample in [
            r#"l8s_gateway_engine_wait_seconds_bucket{le="0.1",engine="engine-finance"} 1"#,
            r#"l8s_gateway_engine_wait_seconds_bucket{le="0.25",engine="engine-finance"} 1"#,
            r#"l8s_gateway_engine_wait_seconds_count{engine="engine-finance"} 2"#,
            r#"l8s_gateway_request_duration_seconds_bucket{le="0.25",route="chat_completions"} 0"#,
            r#"l8s_gateway_request_duration_seconds_count{route="chat_completions"} 2"#,
        ] {
            assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
        }
    }

    #[tokio::test]
    async fn the_gateway_says_whether_each_lemonade_answered_its_last_relay() {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let served = tokio::spawn(async move {
            let (mut socket, _) = engine.accept().await.unwrap();
            let mut request = [0u8; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 19\r\n\r\nlemonade_server_up 1")
                .await
                .unwrap();
        });
        let get = |path: &str| Request::get(path).body(Empty::<Bytes>::new()).unwrap();
        let reached = || async {
            let response = gateway.metrics(&get("/metrics"), None).await;
            let body = response.into_body().collect().await.unwrap().to_bytes();
            String::from_utf8(body.to_vec())
                .unwrap()
                .lines()
                .find_map(|l| {
                    l.strip_prefix(
                        r#"l8s_gateway_lemonade_scrape_ok{engine_service="lemonade-lemonade"} "#,
                    )
                })
                .map(str::to_owned)
        };
        assert_eq!(reached().await, None, "before any relay");
        assert_eq!(
            gateway
                .metrics(&get("/metrics/lemonade"), None)
                .await
                .status(),
            StatusCode::OK
        );
        served.await.unwrap();
        assert_eq!(reached().await.as_deref(), Some("1"));
        assert_eq!(
            gateway
                .metrics(&get("/metrics/lemonade"), None)
                .await
                .status(),
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(reached().await.as_deref(), Some("0"));
    }

    #[tokio::test]
    async fn a_replica_s_service_is_never_read_for_lemonade_s_metrics() {
        let (control, engine) = replica(1);
        let (gateway, engine) = gateway_and_engine(control, engine);
        let relayed = gateway
            .metrics(&Request::get("/metrics/lemonade").body(()).unwrap(), None)
            .await;
        assert_eq!(relayed.status(), StatusCode::OK);
        let text = relayed.into_body().collect().await.unwrap().to_bytes();
        assert!(
            !String::from_utf8_lossy(&text).contains("lemonade-lemonade"),
            "{text:?}"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), engine.accept())
                .await
                .is_err(),
            "the gateway read the replica's metrics"
        );
    }

    #[tokio::test]
    async fn the_metrics_port_serves_get_metrics_alone() {
        let gateway = Gateway::new(
            control().0,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        );
        for (request, status) in [
            (Request::get("/metrics"), StatusCode::OK),
            (Request::post("/metrics"), StatusCode::NOT_FOUND),
            (Request::post("/metrics/lemonade"), StatusCode::NOT_FOUND),
            (Request::get("/v1/models"), StatusCode::NOT_FOUND),
        ] {
            let request = request.body(Empty::<Bytes>::new()).unwrap();
            assert_eq!(
                gateway.metrics(&request, None).await.status(),
                status,
                "{request:?}"
            );
        }
    }

    #[tokio::test]
    async fn lemonades_metrics_are_read_with_its_key_and_relayed_with_none() {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let lemonade = include_str!("../tests/lemonade-metrics.txt");
        let served = tokio::spawn(async move {
            let (mut socket, _) = engine.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut chunk = [0u8; 4096];
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                request.extend_from_slice(&chunk[..n]);
            }
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/plain; version=0.0.4\r\ncontent-length: {}\r\n\r\n{lemonade}",
                        lemonade.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            String::from_utf8(request).unwrap().to_ascii_lowercase()
        });
        let scrape = || {
            Request::get("/metrics/lemonade")
                .body(Empty::<Bytes>::new())
                .unwrap()
        };
        let response = gateway.metrics(&scrape(), None).await;
        let request = served.await.unwrap();
        assert!(
            request.starts_with("get /metrics http/1.1\r\n"),
            "the gateway asked Lemonade for another path"
        );
        assert!(
            request.contains("\r\nauthorization: bearer lemonade-key\r\n"),
            "the gateway didn't send Lemonade's key"
        );
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[CONTENT_TYPE],
            "text/plain; version=0.0.4; charset=utf-8"
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(body.to_vec()).unwrap();
        // Checked first, and never printed, so a failure below can print the text.
        for (what, value) in [
            ("Lemonade's key", "lemonade-key"),
            ("a model's source", "checkpoint"),
        ] {
            let found = text.lines().position(|line| line.contains(value));
            assert!(
                found.is_none(),
                "/metrics/lemonade holds {what} on line {}",
                found.map_or(0, |n| n + 1)
            );
        }
        assert!(
            text.lines()
                .any(|l| l == r#"lemonade_server_up{engine_service="lemonade-lemonade"} 1"#),
            "{text}"
        );
        let dashboard = include_str!("../../../deploy/chart/lemonnetes/files/dashboard.yaml");
        for queried in dashboard
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|word| word.starts_with("lemonade_"))
        {
            assert!(text.contains(queried), "the dashboard queries {queried}");
        }
        assert_eq!(
            gateway.metrics(&scrape(), None).await.status(),
            StatusCode::BAD_GATEWAY,
            "with no Lemonade answering"
        );
    }

    #[tokio::test]
    async fn the_counts_of_users_and_sessions_are_left_out_while_control_cant_decide_and_an_unknown_expiry_always()
     {
        for (control, users) in [(unlisted(), false), (control().0, true)] {
            let gateway = Gateway::new(
                control,
                Some("lemonade-key".to_owned()),
                ROOMY,
                IDLE,
                PARALLEL,
            );
            let response = gateway
                .metrics(
                    &Request::get("/metrics")
                        .body(Empty::<Bytes>::new())
                        .unwrap(),
                    None,
                )
                .await;
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let text = String::from_utf8(body.to_vec()).unwrap();
            for sample in ["l8s_users 1", "l8s_sessions 1"] {
                assert_eq!(text.lines().any(|line| line == sample), users, "{text}");
            }
            assert_eq!(text.contains("l8s_users "), users, "{text}");
            let current = if users { "1" } else { "0" };
            assert!(
                text.lines()
                    .any(|l| l == format!("l8s_gateway_control_current {current}")),
                "{text}"
            );
            assert!(
                !text.contains("l8s_gateway_certificate_expiration_timestamp_seconds "),
                "/metrics lists an expiry it doesn't know"
            );
        }
    }

    #[tokio::test]
    async fn every_answer_carries_the_label_once_the_session_is_known_and_none_before() {
        let gateway = Arc::new(Gateway::new(
            control().0,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let call = |path: &str, key: &str, body: &'static str| {
            Request::post(path)
                .header(AUTHORIZATION, format!("Bearer {key}"))
                .body(Full::new(Bytes::from_static(body.as_bytes())))
                .unwrap()
        };
        let refused = gateway
            .clone()
            .handle(call("/v1/chat/completions", KEY, "not json"))
            .await
            .unwrap();
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        let value: Value =
            serde_json::from_str(refused.headers()[label::HEADER].to_str().unwrap()).unwrap();
        assert_eq!(
            value,
            json!({"version": 1, "confidentiality": ["finance"], "integrity": "untrusted"})
        );
        for (path, key) in [
            ("/v1/chat/completions", "l8s-unknown"),
            ("/api/v1/pull", KEY),
        ] {
            let response = gateway.clone().handle(call(path, key, "{}")).await.unwrap();
            assert!(!response.status().is_success(), "{path}");
            assert!(response.headers().get(label::HEADER).is_none(), "{path}");
        }
        let unknown = gateway
            .clone()
            .handle(call("/v1/chat/completions", "l8s-unknown", "{}"))
            .await
            .unwrap();
        assert_eq!(unknown.headers()[CONNECTION], "close");
    }

    #[tokio::test]
    async fn every_answer_before_the_key_is_checked_closes_the_connection() {
        let gateway = Arc::new(Gateway::new(
            control().0,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        for (request, status) in [
            (Request::post("/v1/completions"), StatusCode::NOT_FOUND),
            (
                Request::get("/v1/embeddings"),
                StatusCode::METHOD_NOT_ALLOWED,
            ),
            (Request::get("/readyz"), StatusCode::OK),
        ] {
            let request = request.body(Empty::<Bytes>::new()).unwrap();
            let shown = format!("{request:?}");
            let response = gateway.clone().handle(request).await.unwrap();
            assert_eq!(response.status(), status, "{shown}");
            assert_eq!(response.headers()[CONNECTION], "close", "{shown}");
        }
    }

    #[tokio::test]
    async fn a_request_refused_while_the_gateway_or_its_engine_isnt_ready_says_when_to_retry() {
        let gateway = Arc::new(Gateway::new(
            unlisted(),
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let request = Request::post("/v1/chat/completions")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Full::new(Bytes::from_static(
                br#"{"model": "Qwen3-0.6B", "messages": []}"#,
            )))
            .unwrap();
        let response = gateway.handle(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[RETRY_AFTER], "5");
        for anthropic in [false, true] {
            let not_ready = Refusal::from(ErrorReply::from(ErrorCode::NotReady));
            assert_eq!(refused(&not_ready, anthropic).headers()[RETRY_AFTER], "5");
            let denied = Refusal::new(StatusCode::FORBIDDEN, "denied", "no");
            assert!(
                refused(&denied, anthropic)
                    .headers()
                    .get(RETRY_AFTER)
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn a_request_whose_engine_isnt_ready_waits_until_it_is() {
        let (control, mut slices, ready, _deployments, engine, _models) = unready();
        let (gateway, engine) = gateway_and_engine(control.clone(), engine);
        let call = tokio::spawn(gateway.handle(chat(KEY, "/v1/chat/completions", CHAT)));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!call.is_finished(), "held while the engine isn't ready");

        slices.apply_watcher_event(&watcher::Event::Apply(ready));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::Apply(EndpointSlice::default())));
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
            .await
            .unwrap()
            .unwrap();
        received(&mut socket).await;
        answer(call, socket).await;
    }

    #[tokio::test]
    async fn a_request_whose_engine_stays_unready_through_the_hold_is_refused_as_not_ready() {
        let (control, _slices, _ready, _deployments, engine, _models) = unready();
        let (gateway, _engine) = gateway_and_engine(control, engine);
        let gateway = Arc::new(
            Arc::into_inner(gateway)
                .unwrap()
                .with_hold(Duration::from_millis(300)),
        );
        let started = Instant::now();
        let response = gateway
            .handle(chat(KEY, "/v1/chat/completions", CHAT))
            .await
            .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let refusal: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(refusal["error"]["code"], "not_ready");
    }

    #[tokio::test]
    async fn a_request_waiting_for_a_slot_on_an_engine_an_upgrade_replaces_goes_to_its_replacement()
    {
        let (control, mut slices, ready, mut deployments, engine, _models) = unready();
        let address = engine.local_addr().unwrap().to_string();
        slices.apply_watcher_event(&watcher::Event::Apply(ready));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::Apply(EndpointSlice::default())));
        let engine = tokio::net::TcpListener::from_std(engine).unwrap();
        let gateway = Arc::new(Gateway::new(
            control.clone(),
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            1,
        ));
        let streamed = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#;
        let holder = tokio::spawn(gateway.clone().handle(chat(
            KEY,
            "/v1/chat/completions",
            streamed,
        )));
        let (mut first, _) = engine.accept().await.unwrap();
        received(&mut first).await;
        first
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
            .await
            .unwrap();
        let holder = holder.await.unwrap().unwrap();
        let streaming = tokio::spawn(holder.into_body().collect());
        let queued = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!queued.is_finished(), "waits for the engine's one slot");

        // The upgrade's new engine, under a new name, and the old one deleted.
        let (_, _, _, old, _, _) = objects(0);
        let mut new = old.clone();
        new.metadata = meta("engine-finance-2");
        deployments.apply_watcher_event(&watcher::Event::Apply(new.clone()));
        deployments.apply_watcher_event(&watcher::Event::Delete(old));
        control.observe::<ModelDeployment>(&Ok(watcher::Event::Apply(new)));
        control.registrations([(
            address,
            Some(BTreeSet::from(["engine-finance-2".to_owned()])),
        )]);
        first
            .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
            .await
            .unwrap();
        streaming.await.unwrap().unwrap();

        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
            .await
            .expect("the queued request reaches the replacement")
            .unwrap();
        let sent = received(&mut socket).await;
        assert!(sent.contains("user.engine-finance-2"), "{sent}");
        answer(queued, socket).await;
    }

    /// A gateway with `slot_wait` and `hold`, whose one engine's one slot a stream holds: the
    /// stream's engine socket, its collected body, the control, the engine's listener, its address,
    /// and the writers of its deployments and models.
    async fn held_by_a_stream(
        slot_wait: Duration,
        hold: Duration,
    ) -> (
        Arc<Gateway>,
        tokio::net::TcpStream,
        tokio::task::JoinHandle<Result<http_body_util::Collected<Bytes>, BoxError>>,
        Control,
        tokio::net::TcpListener,
        String,
        (Writer<ModelDeployment>, Writer<Model>),
    ) {
        let (control, mut slices, ready, deployments, engine, models) = unready();
        let address = engine.local_addr().unwrap().to_string();
        slices.apply_watcher_event(&watcher::Event::Apply(ready));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::Apply(EndpointSlice::default())));
        let engine = tokio::net::TcpListener::from_std(engine).unwrap();
        let gateway = Arc::new(
            Gateway::new(
                control.clone(),
                Some("lemonade-key".to_owned()),
                ROOMY,
                IDLE,
                1,
            )
            .with_waits(HEADERS_TIMEOUT, slot_wait)
            .with_hold(hold),
        );
        let streamed = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#;
        let holder = tokio::spawn(gateway.clone().handle(chat(
            KEY,
            "/v1/chat/completions",
            streamed,
        )));
        let (mut first, _) = engine.accept().await.unwrap();
        received(&mut first).await;
        first
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
            .await
            .unwrap();
        let holder = holder.await.unwrap().unwrap();
        let streaming = tokio::spawn(holder.into_body().collect());
        (
            gateway,
            first,
            streaming,
            control,
            engine,
            address,
            (deployments, models),
        )
    }

    /// Returns once a request waits for a slot of `engine`, or fails after 5 s.
    async fn waits_at(gateway: &Gateway, engine: &str) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while waiting(gateway, engine) < 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no request waited for a slot of {engine}"));
    }

    /// The audit lines in `logged` that name `event`.
    fn audited(logged: &Captured, event: &str) -> usize {
        String::from_utf8_lossy(&logged.0.lock().unwrap())
            .lines()
            .filter(|line| line.contains(&format!(r#""{event}""#)))
            .count()
    }

    #[test]
    fn a_padded_request_switched_to_its_engines_replacement_while_it_waits_is_charged_once_opens_once_and_names_it()
     {
        let logged = Captured::default();
        let seen = logged.clone();
        let _logging = log_json(move || seen.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (gateway, mut first, streaming, control, engine, address, (mut deployments, mut models)) =
                held_by_a_stream(SLOT_WAIT, Duration::from_millis(200)).await;
            let opened_before = audited(&logged, "request_opened");
            let mut padded =
                br#"{"model":"Qwen3-0.6B","max_tokens":1,"reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]}"#
                    .to_vec();
            padded.resize(1 << 20, b' ');
            let padded = Bytes::from(padded);
            let charge = fields::check(Route::ChatCompletions, &padded)
                .unwrap()
                .body_for("")
                .capacity()
                + NAME_ROOM
                + THINKING_ROOM;
            let queued = tokio::spawn(gateway.clone().handle(sized(KEY, padded)));
            waits_at(&gateway, "engine-finance").await;
            let held = || ROOMY as usize - gateway.body_budget.available_permits();
            assert_eq!(held(), charge, "it holds its compact body's allocation while it waits");
            let share = (ROOMY / WAITING_SHARE) as usize;
            let room = || {
                gateway
                    .waiting_shares
                    .lock()
                    .values()
                    .map(|share| share.available_permits())
                    .sum::<usize>()
            };
            assert_eq!(room(), share - charge, "it holds room in its label's share");
            // The replacement is full too, so the request waits there as well.
            let replacement = Arc::new(Semaphore::new(0));
            gateway.engines.lock().insert(
                "engine-finance-2".to_owned(),
                (
                    Arc::new(Semaphore::new(1 + ENGINE_WAITING)),
                    Arc::clone(&replacement),
                    1,
                ),
            );
            // Meanwhile the operator makes the model's thinking optional, with sampling for each mode.
            let (_, _, mut model, _, _, _) = objects(0);
            model.spec.thinking = Some(Thinking::Optional);
            model.spec.thinking_sampling = Some(Sampling {
                temperature: Some(0.6),
                top_p: None,
                top_k: Some(20),
                min_p: None,
                presence_penalty: None,
            });
            models.apply_watcher_event(&watcher::Event::Apply(model));

            let (_, _, _, old, _, _) = objects(0);
            let mut new = old.clone();
            new.metadata = meta("engine-finance-2");
            deployments.apply_watcher_event(&watcher::Event::Apply(new.clone()));
            deployments.apply_watcher_event(&watcher::Event::Delete(old));
            control.registrations([(
                address,
                Some(BTreeSet::from(["engine-finance-2".to_owned()])),
            )]);
            control.observe::<ModelDeployment>(&Ok(watcher::Event::Apply(new)));
            waits_at(&gateway, "engine-finance-2").await;
            assert_eq!(held(), charge, "charged once, at the replacement too");
            assert_eq!(room(), share - charge, "the same room, not taken again");
            replacement.add_permits(1);

            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
                .await
                .expect("the request reaches the replacement")
                .unwrap();
            assert!(held() <= charge, "charged once: {} of {charge}", held());
            let sent = received(&mut socket).await;
            for part in [
                r#""model":"user.engine-finance-2""#,
                r#""chat_template_kwargs":{"enable_thinking":true}"#,
                r#""temperature":0.6"#,
                r#""top_k":20"#,
            ] {
                assert!(sent.contains(part), "{part} in {sent}");
            }
            answer(queued, socket).await;
            assert_eq!(
                audited(&logged, "request_opened") - opened_before,
                1,
                "the request opened once"
            );
            assert_eq!(audited(&logged, "request_failed"), 0, "and didn't fail");
            first
                .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
                .await
                .unwrap();
            streaming.await.unwrap().unwrap();
        });
    }

    #[test]
    fn a_request_whose_engine_turns_unready_while_it_waits_and_stays_so_is_refused_with_one_audit_line()
     {
        let logged = Captured::default();
        let seen = logged.clone();
        let _logging = log_json(move || seen.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (gateway, mut first, streaming, control, _engine, address, _writers) =
                held_by_a_stream(SLOT_WAIT, Duration::from_millis(200)).await;
            let mut at = logged.0.lock().unwrap().len();
            let queued = tokio::spawn(gateway.clone().handle(chat(
                KEY,
                "/v1/chat/completions",
                CHAT,
            )));
            waits_at(&gateway, "engine-finance").await;
            // Lemonade no longer lists the engine, as after it restarted, and doesn't within the hold.
            control.registrations([(address, Some(BTreeSet::new()))]);
            let refused = tokio::time::timeout(Duration::from_secs(5), queued)
                .await
                .expect("refused once its hold ran out")
                .unwrap()
                .unwrap();
            assert_eq!(refusal_code(refused).await, "not_ready");
            forbade_once(&logged, &mut at, "not_ready");
            assert_eq!(audited(&logged, "request_failed"), 0);
            first
                .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
                .await
                .unwrap();
            streaming.await.unwrap().unwrap();
        });
    }

    #[tokio::test]
    async fn a_request_whose_engine_is_replaced_after_it_opens_and_before_it_waits_goes_to_the_replacement()
     {
        let (control, mut slices, ready, mut deployments, engine, _models) = unready();
        let address = engine.local_addr().unwrap().to_string();
        slices.apply_watcher_event(&watcher::Event::Apply(ready));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::Apply(EndpointSlice::default())));
        let engine = tokio::net::TcpListener::from_std(engine).unwrap();
        let gateway = Arc::new(Gateway::new(
            control.clone(),
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            1,
        ));
        let streamed = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#;
        let holder = tokio::spawn(gateway.clone().handle(chat(
            KEY,
            "/v1/chat/completions",
            streamed,
        )));
        let (mut first, _) = engine.accept().await.unwrap();
        received(&mut first).await;
        first
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
            .await
            .unwrap();
        let holder = holder.await.unwrap().unwrap();
        let streaming = tokio::spawn(holder.into_body().collect());

        // The request opens on the old engine, whose one slot the stream holds.
        let key = KeyHash::of(KEY);
        let model = Name::new("Qwen3-0.6B").unwrap();
        let mut opened = gateway
            .open_held(&key, &model, "/v1/chat/completions")
            .await
            .unwrap();
        let guard = Opened {
            control: control.clone(),
            key,
            request: opened.request,
            open: true,
        };
        // Then, before it waits for that slot, the upgrade replaces the engine.
        let (_, _, _, old, _, _) = objects(0);
        let mut new = old.clone();
        new.metadata = meta("engine-finance-2");
        deployments.apply_watcher_event(&watcher::Event::Apply(new.clone()));
        deployments.apply_watcher_event(&watcher::Event::Delete(old));
        control.registrations([(
            address,
            Some(BTreeSet::from(["engine-finance-2".to_owned()])),
        )]);
        control.observe::<ModelDeployment>(&Ok(watcher::Event::Apply(new)));

        let dispatched = tokio::time::timeout(
            Duration::from_secs(5),
            gateway.dispatched(&key, &model, "finance", 1, &mut opened, guard),
        )
        .await
        .expect("the request waited on the replaced engine's slot")
        .unwrap();
        assert_eq!(dispatched.engine.deployment, "engine-finance-2");
        drop(dispatched);
        first
            .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
            .await
            .unwrap();
        streaming.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_request_whose_engine_goes_near_the_end_of_its_slot_wait_is_refused_when_that_ends() {
        // A 1 s slot wait, and a hold long enough to outlast it.
        let (gateway, mut first, streaming, control, engine, address, _writers) =
            held_by_a_stream(Duration::from_secs(1), Duration::from_secs(10)).await;
        let queued = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        waits_at(&gateway, "engine-finance").await;
        // Lemonade lists the engine no more, as it restarts, so the request waits for it again.
        control.registrations([(address.clone(), Some(BTreeSet::new()))]);
        tokio::time::sleep(Duration::from_millis(1200)).await;
        // After the slot wait, the stream ends and the engine is back, with its slot free.
        first
            .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
            .await
            .unwrap();
        streaming.await.unwrap().unwrap();
        control.registrations([(address, Some(BTreeSet::from(["engine-finance".to_owned()])))]);
        let refused = tokio::select! {
            answer = queued => answer.unwrap().unwrap(),
            _ = engine.accept() => panic!("the request went to its engine after its slot wait"),
        };
        assert_eq!(refusal_code(refused).await, "engine_busy");
    }

    #[tokio::test]
    async fn a_request_waiting_for_a_slot_goes_to_its_engines_replacement_while_the_old_one_still_answers()
     {
        let (control, mut slices, ready, mut deployments, engine, _models) = unready();
        let address = engine.local_addr().unwrap().to_string();
        slices.apply_watcher_event(&watcher::Event::Apply(ready));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::Apply(EndpointSlice::default())));
        let engine = tokio::net::TcpListener::from_std(engine).unwrap();
        let gateway = Arc::new(Gateway::new(
            control.clone(),
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            1,
        ));
        let streamed = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#;
        let holder = tokio::spawn(gateway.clone().handle(chat(
            KEY,
            "/v1/chat/completions",
            streamed,
        )));
        let (mut first, _) = engine.accept().await.unwrap();
        received(&mut first).await;
        first
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
            .await
            .unwrap();
        let holder = holder.await.unwrap().unwrap();
        let streaming = tokio::spawn(holder.into_body().collect());
        let queued = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!queued.is_finished(), "waits for the engine's one slot");

        // The upgrade's new engine, under a new name, and the old one deleted, whose answer goes on.
        let (_, _, _, old, _, _) = objects(0);
        let mut new = old.clone();
        new.metadata = meta("engine-finance-2");
        deployments.apply_watcher_event(&watcher::Event::Apply(new.clone()));
        deployments.apply_watcher_event(&watcher::Event::Delete(old));
        control.registrations([(
            address,
            Some(BTreeSet::from(["engine-finance-2".to_owned()])),
        )]);
        control.observe::<ModelDeployment>(&Ok(watcher::Event::Apply(new)));

        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
            .await
            .expect("the queued request reaches the replacement while the old answer goes on")
            .unwrap();
        let sent = received(&mut socket).await;
        assert!(sent.contains("user.engine-finance-2"), "{sent}");
        answer(queued, socket).await;
        first
            .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
            .await
            .unwrap();
        streaming.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn liveness_is_the_health_ports_alone_while_readiness_needs_control_current() {
        for (control, ready) in [
            (unlisted(), StatusCode::SERVICE_UNAVAILABLE),
            (control().0, StatusCode::OK),
        ] {
            let gateway = Arc::new(Gateway::new(
                control,
                Some("lemonade-key".to_owned()),
                ROOMY,
                IDLE,
                PARALLEL,
            ));
            for (path, status) in [("/readyz", ready), ("/livez", StatusCode::NOT_FOUND)] {
                let response = gateway
                    .clone()
                    .handle(Request::get(path).body(Empty::<Bytes>::new()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(response.status(), status, "{path}");
                assert!(response.headers().get(label::HEADER).is_none(), "{path}");
                assert!(response.headers().get(RETRY_AFTER).is_none(), "{path}");
            }
        }
        for (request, status) in [
            (Request::get("/livez"), StatusCode::OK),
            (Request::post("/livez"), StatusCode::NOT_FOUND),
            (Request::get("/readyz"), StatusCode::NOT_FOUND),
            (Request::get("/v1/models"), StatusCode::NOT_FOUND),
        ] {
            let request = request.body(Empty::<Bytes>::new()).unwrap();
            assert_eq!(live(&request).status(), status, "{request:?}");
        }
    }

    #[tokio::test]
    async fn the_messages_api_refuses_in_anthropics_shape_with_the_code_in_its_message() {
        let gateway = Arc::new(Gateway::new(
            control().0,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let call = |path: &str, key: &str, body: &'static str| {
            Request::post(path)
                .header("x-api-key", key)
                .body(Full::new(Bytes::from_static(body.as_bytes())))
                .unwrap()
        };
        for (key, body, status, kind, code) in [
            (
                KEY,
                r#"{"model": "Qwen3-0.6B", "messages": [], "ctx_size": 4096}"#,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "operator_field",
            ),
            (
                "l8s-unknown",
                "{}",
                StatusCode::UNAUTHORIZED,
                "authentication_error",
                "invalid_api_key",
            ),
            (
                KEY,
                r#"{"model": "Other", "messages": []}"#,
                StatusCode::FORBIDDEN,
                "permission_error",
                "no_deployment_for_label",
            ),
        ] {
            let response = gateway
                .clone()
                .handle(call("/v1/messages", key, body))
                .await
                .unwrap();
            assert_eq!(response.status(), status);
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let refusal: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(refusal["type"], "error", "{refusal}");
            assert_eq!(refusal["error"]["type"], kind, "{refusal}");
            let message = refusal["error"]["message"].as_str().unwrap();
            assert!(message.starts_with(&format!("{code}: ")), "{refusal}");
        }
        let chat = gateway
            .handle(call("/v1/chat/completions", "l8s-unknown", "{}"))
            .await
            .unwrap();
        let body = chat.into_body().collect().await.unwrap().to_bytes();
        let refusal: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(refusal["error"]["code"], "invalid_api_key", "{refusal}");
    }

    #[tokio::test]
    async fn an_unknown_key_is_refused_before_its_body_is_read() {
        let gateway = Arc::new(Gateway::new(
            control().0,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let never_ends = StreamBody::new(stream::pending::<Result<Frame<Bytes>, Infallible>>());
        let request = Request::post("/v1/chat/completions")
            .header(AUTHORIZATION, "Bearer l8s-unknown")
            .body(never_ends)
            .unwrap();
        let response = tokio::time::timeout(Duration::from_secs(5), gateway.handle(request))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
            "invalid_api_key"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_waits_for_room_in_the_byte_budget_before_it_is_read_and_is_counted_while_held()
    {
        // A body takes twice its length while it's read: 64 bytes fill 128.
        let gateway = Arc::new(Gateway::new(
            control().0,
            Some("lemonade-key".to_owned()),
            128,
            IDLE,
            PARALLEL,
        ));
        let request = |length: usize, polled: Arc<AtomicBool>| {
            let body = StreamBody::new(stream::poll_fn(move |_| {
                polled.store(true, Ordering::SeqCst);
                Poll::<Option<Result<Frame<Bytes>, Infallible>>>::Pending
            }));
            Request::post("/v1/chat/completions")
                .header(AUTHORIZATION, format!("Bearer {KEY}"))
                .header(CONTENT_LENGTH, length)
                .body(body)
                .unwrap()
        };
        let (first, second) = (Arc::default(), Arc::<AtomicBool>::default());
        let held = || async {
            let response = gateway
                .metrics(
                    &Request::get("/metrics")
                        .body(Empty::<Bytes>::new())
                        .unwrap(),
                    None,
                )
                .await;
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let text = String::from_utf8(body.to_vec()).unwrap();
            assert!(
                text.lines()
                    .any(|l| l == "l8s_gateway_body_budget_bytes 128")
            );
            text.lines()
                .find_map(|l| l.strip_prefix("l8s_gateway_bodies_held_bytes "))
                .map(str::to_owned)
        };
        assert_eq!(held().await.as_deref(), Some("0"));
        let filling = tokio::spawn(gateway.clone().handle(request(64, Arc::clone(&first))));
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(first.load(Ordering::SeqCst));
        assert_eq!(held().await.as_deref(), Some("128"));
        let waiting = tokio::spawn(gateway.clone().handle(request(10, Arc::clone(&second))));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!second.load(Ordering::SeqCst));
        filling.abort();
        assert!(filling.await.unwrap_err().is_cancelled());
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(second.load(Ordering::SeqCst));
        assert_eq!(held().await.as_deref(), Some("20"));
        waiting.abort();
        assert!(waiting.await.unwrap_err().is_cancelled());
        assert_eq!(held().await.as_deref(), Some("0"));
    }

    /// A chat request under `key` with `body`, and its `Content-Length`.
    fn sized(key: &str, body: impl Into<Bytes>) -> Request<Full<Bytes>> {
        let body = body.into();
        Request::post("/v1/chat/completions")
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .header(CONTENT_LENGTH, body.len())
            .body(Full::new(body))
            .unwrap()
    }

    /// Fills `engine`'s slots with requests under `key` that it takes and never answers, and
    /// returns them with their sockets.
    async fn fill(
        gateway: &Arc<Gateway>,
        engine: &tokio::net::TcpListener,
        key: &str,
    ) -> Vec<(
        tokio::task::JoinHandle<Result<Response<Body>, Infallible>>,
        tokio::net::TcpStream,
    )> {
        let mut held = Vec::new();
        for _ in 0..gateway.engine_parallel {
            let call = tokio::spawn(gateway.clone().handle(chat(
                key,
                "/v1/chat/completions",
                CHAT,
            )));
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            held.push((call, socket));
        }
        held
    }

    /// Sends `requests` to the engine-finance that `fill` filled, and returns them once all wait for
    /// its slots.
    async fn queue(
        gateway: &Arc<Gateway>,
        requests: impl IntoIterator<Item = Request<Full<Bytes>>>,
    ) -> Vec<tokio::task::JoinHandle<Result<Response<Body>, Infallible>>> {
        let calls: Vec<_> = requests
            .into_iter()
            .map(|request| tokio::spawn(gateway.clone().handle(request)))
            .collect();
        tokio::time::timeout(Duration::from_secs(5), async {
            while waiting(gateway, "engine-finance") < calls.len() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the requests didn't wait for a slot");
        calls
    }

    /// The requests waiting for a slot of `engine`.
    fn waiting(gateway: &Gateway, engine: &str) -> usize {
        gateway
            .waits
            .lock()
            .get(engine)
            .map_or(0, |w| w.waiting.values().sum())
    }

    /// Answers a request `engine` takes, and returns its client's status.
    async fn answered(
        call: tokio::task::JoinHandle<Result<Response<Body>, Infallible>>,
        engine: &tokio::net::TcpListener,
    ) -> StatusCode {
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
            .await
            .expect("the request never reached its engine")
            .unwrap();
        received(&mut socket).await;
        let response = tokio::spawn(answer(call, socket));
        response.await.unwrap();
        StatusCode::OK
    }

    #[tokio::test]
    async fn a_replica_engine_takes_as_many_requests_at_once_as_its_slots_and_the_rest_wait() {
        let (control, engine) = replica(1);
        let (gateway, engine) = gateway_and_engine(control, engine);
        assert!(gateway.engine_parallel > 1);
        let first = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        let second = queue(&gateway, [chat(KEY, "/v1/chat/completions", CHAT)]).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(300), engine.accept())
                .await
                .is_err(),
            "the second request reached the engine while its one slot was busy"
        );
        let metrics = gateway
            .metrics(&Request::get("/metrics").body(()).unwrap(), None)
            .await;
        let text = String::from_utf8(
            metrics
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        for state in ["running", "waiting"] {
            assert!(
                text.lines()
                    .any(|l| l.starts_with("l8s_gateway_engine_requests{")
                        && l.contains(r#"engine="engine-finance""#)
                        && l.contains(&format!(r#"state="{state}""#))
                        && l.ends_with(" 1")),
                "{state}: {text}"
            );
        }
        answer(first, socket).await;
        assert_eq!(
            answered(second.into_iter().next().unwrap(), &engine).await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn a_replica_gets_its_model_s_own_name_and_no_lemonade_key_and_is_never_cold() {
        let (control, engine) = replica(1);
        let (gateway, engine) = gateway_and_engine(control, engine);
        let call = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        let (mut socket, _) = engine.accept().await.unwrap();
        let sent = received(&mut socket).await.to_lowercase();
        assert!(sent.contains(r#""model":"qwen3-0.6b""#), "{sent}");
        assert!(!sent.contains("user."), "{sent}");
        assert!(!sent.contains("authorization"), "{sent}");
        let answer = r#"{"model": "Qwen3-0.6B", "choices": [{"message": {"content": "42"}}]}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[preload::COLD_START], "false");
    }

    #[tokio::test]
    async fn a_gateway_with_no_lemonade_key_sends_none() {
        let (control, _sessions, engine) = control();
        let engine = tokio::net::TcpListener::from_std(engine).unwrap();
        let gateway = Arc::new(Gateway::new(control, None, ROOMY, IDLE, PARALLEL));
        let call = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        let (mut socket, _) = engine.accept().await.unwrap();
        let sent = received(&mut socket).await.to_lowercase();
        assert!(!sent.contains("authorization"), "{sent}");
        answer(call, socket).await;
    }

    #[tokio::test]
    async fn a_route_a_replica_doesn_t_serve_is_refused_at_once_saying_which_it_serves() {
        let (control, engine) = replica(1);
        let (gateway, engine) = gateway_and_engine(control, engine);
        let request = Request::post("/v1/messages")
            .header("x-api-key", KEY)
            .body(Full::new(Bytes::from_static(
                br#"{"model": "Qwen3-0.6B", "max_tokens": 8, "messages": [{"role": "user", "content": "hi"}]}"#,
            )))
            .unwrap();
        let started = Instant::now();
        let response = gateway.clone().handle(request).await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(1), "it waited");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body: Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        // Anthropic's error shape, which names the code in its message.
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.starts_with("route_not_served: "), "{body}");
        assert!(
            message.contains("they serve /v1/chat/completions"),
            "{message}"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), engine.accept())
                .await
                .is_err(),
            "the request reached the engine"
        );
    }

    #[tokio::test]
    async fn a_replica_s_slot_comes_back_when_its_answer_ends_not_when_its_client_leaves() {
        let (control, engine) = replica(1);
        let (gateway, engine) = gateway_and_engine(control, engine);
        let streamed = || {
            let mut request = chat(KEY, "/v1/chat/completions", CHAT);
            *request.body_mut() = Full::new(Bytes::from_static(
                br#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#,
            ));
            request
        };
        // A replica, as Plasm's front does, goes on with an answer whose client left.
        let first = tokio::spawn(gateway.clone().handle(streamed()));
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
            .await
            .unwrap();
        let event = |text: &str| format!("{:x}\r\n{text}\r\n", text.len());
        socket
            .write_all(
                event("data: {\"choices\": [{\"delta\": {\"content\": \"1\"}}]}\n\n").as_bytes(),
            )
            .await
            .unwrap();
        let response = first.await.unwrap().unwrap();
        let mut body = response.into_body();
        body.frame().await.unwrap().unwrap();
        drop(body);
        // The client is gone, and the engine is still answering it: a second request waits.
        let second = tokio::spawn(gateway.clone().handle(streamed()));
        assert!(
            tokio::time::timeout(Duration::from_millis(500), engine.accept())
                .await
                .is_err(),
            "the second request reached the replica while it still answered the first"
        );
        socket
            .write_all(format!("{}0\r\n\r\n", event("data: [DONE]\n\n")).as_bytes())
            .await
            .unwrap();
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
            .await
            .expect("the second request never reached the replica once it was free")
            .unwrap();
        received(&mut socket).await;
        second.abort();
    }

    #[tokio::test]
    async fn a_replica_s_slot_stays_taken_while_it_answers_a_client_that_left_before_its_head() {
        let (control, engine) = replica(1);
        let (gateway, engine) = gateway_and_engine(control, engine);
        let first = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        let second = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(500), engine.accept())
                .await
                .is_err(),
            "the second request reached the replica while it still answered the first"
        );
        let answer = r#"{"model": "x", "choices": [{"message": {"content": "42"}}]}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        assert_eq!(answered(second, &engine).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_replica_s_slot_stays_taken_while_it_ends_an_answer_whose_client_left_mid_body() {
        let (control, engine) = replica(1);
        let (gateway, engine) = gateway_and_engine(control, engine);
        let first = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        let answer = r#"{"model": "x", "choices": [{"message": {"content": "42"}}]}"#;
        let (start, rest) = answer.split_at(10);
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{start}",
                    answer.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        // The gateway is reading the answer's body when its client leaves.
        tokio::time::sleep(Duration::from_millis(200)).await;
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        let second = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(500), engine.accept())
                .await
                .is_err(),
            "the second request reached the replica while it still answered the first"
        );
        socket.write_all(rest.as_bytes()).await.unwrap();
        assert_eq!(answered(second, &engine).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_replica_s_slot_stays_taken_while_it_answers_a_client_whose_wait_for_its_head_ran_out()
     {
        let (control, engine) = replica(1);
        let gateway = Arc::new(
            Gateway::new(
                control,
                Some("lemonade-key".to_owned()),
                ROOMY,
                IDLE,
                PARALLEL,
            )
            .with_waits(Duration::from_millis(200), SLOT_WAIT),
        );
        let engine = tokio::net::TcpListener::from_std(engine).unwrap();
        let first = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        let response = first.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let second = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(500), engine.accept())
                .await
                .is_err(),
            "the second request reached the replica while it still answered the first"
        );
        let answer = r#"{"model": "x", "choices": [{"message": {"content": "42"}}]}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        assert_eq!(answered(second, &engine).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_replica_s_slot_stays_taken_while_its_answer_is_silent_past_its_clients_idle_wait() {
        let (control, engine) = replica(1);
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            Duration::from_millis(200),
            PARALLEL,
        ));
        let engine = tokio::net::TcpListener::from_std(engine).unwrap();
        let first = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        let answer = r#"{"model": "x", "choices": [{"message": {"content": "42"}}]}"#;
        let (start, rest) = answer.split_at(10);
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{start}",
                    answer.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        // The engine goes silent past the idle wait, and then goes on.
        let response = first.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let second = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(500), engine.accept())
                .await
                .is_err(),
            "the second request reached the replica while it still answered the first"
        );
        socket.write_all(rest.as_bytes()).await.unwrap();
        assert_eq!(answered(second, &engine).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_replica_s_failure_with_no_json_body_points_at_its_server_s_log() {
        let (control, engine) = replica(1);
        let (gateway, engine) = gateway_and_engine(control, engine);
        let call = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        socket
            .write_all(b"HTTP/1.1 500 Internal Server Error\r\ncontent-type: text/plain\r\ncontent-length: 4\r\n\r\noops")
            .await
            .unwrap();
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&body);
        assert!(
            body.contains("l8s logs replica shows its server's"),
            "{body}"
        );
        assert!(!body.contains("Lemonade"), "{body}");
    }

    #[test]
    fn a_replica_lists_its_routes_from_the_gateway_s_engine_routes_in_the_crd_and_the_chart() {
        let served: BTreeSet<&str> = PATHS
            .iter()
            .filter(|(_, served)| matches!(served, Served::Engine(_)))
            .map(|(path, _)| *path)
            .collect();
        assert_eq!(served, control::crd::ROUTES.into_iter().collect());
        let schema: Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../deploy/chart/lemonnetes/values.schema.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let chart: BTreeSet<&str> = schema["properties"]["models"]["items"]["anyOf"][1]["properties"]
            ["replica"]["properties"]["routes"]["items"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(chart, served);
    }

    #[tokio::test]
    async fn a_persons_stalled_bodies_hold_at_most_a_quarter_across_their_keys() {
        let alice: &[&str] = &["l8s-a1", "l8s-a2", "l8s-a3", "l8s-a4"];
        let (control, engines) = world(
            &["finance", "legal"],
            &[("alice", "finance", alice), ("bob", "legal", &["l8s-b"])],
            false,
        );
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            128 << 20,
            IDLE,
            PARALLEL,
        ));
        // Two bodies per key that say 16 MiB and never arrive: 256 MiB, twice the budget.
        let stalled: Vec<_> = alice
            .iter()
            .chain(alice)
            .map(|key| {
                let body = StreamBody::new(stream::pending::<Result<Frame<Bytes>, Infallible>>());
                tokio::spawn(
                    gateway.clone().handle(
                        Request::post("/v1/chat/completions")
                            .header(AUTHORIZATION, format!("Bearer {key}"))
                            .header(CONTENT_LENGTH, 16 << 20)
                            .body(body)
                            .unwrap(),
                    ),
                )
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            gateway.body_budget.available_permits(),
            (128 << 20) - (32 << 20),
            "alice holds a quarter, whichever keys she sends with"
        );
        let victim = tokio::spawn(gateway.clone().handle(chat(
            "l8s-b",
            "/v1/chat/completions",
            CHAT,
        )));
        assert_eq!(answered(victim, &engines[1]).await, StatusCode::OK);
        for request in stalled {
            request.abort();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn padded_bodies_waiting_behind_a_full_engine_hold_only_what_goes_on_and_leave_other_labels_alone()
     {
        let keys: &[&str] = &["l8s-c1", "l8s-c2", "l8s-c3", "l8s-c4"];
        // A short chat request padded with spaces to 16 MiB: it reads as 32 MiB, but sends only its own bytes.
        let mut padded =
            br#"{"model":"Qwen3-0.6B","max_tokens":1,"messages":[{"role":"user","content":"hi"}]}"#
                .to_vec();
        padded.resize(16 << 20, b' ');
        let padded = Bytes::from(padded);
        // From one person's four keys, whose share lets one read at a time; and from four people.
        let one: Vec<(&str, &str, &[&str])> = vec![("carol", "finance", keys)];
        let four: Vec<(&str, &str, &[&str])> = ["carol", "erin", "frank", "grace"]
            .into_iter()
            .zip(keys)
            .map(|(name, key)| (name, "finance", std::slice::from_ref(key)))
            .collect();
        for (holders, waiters) in [(one, 1), (four, keys.len())] {
            let mut people = holders;
            people.push(("dave", "finance", &["l8s-d"]));
            people.push(("bob", "legal", &["l8s-b"]));
            let (control, engines) = world(&["finance", "legal"], &people, false);
            let gateway = Arc::new(Gateway::new(
                control,
                Some("lemonade-key".to_owned()),
                128 << 20,
                IDLE,
                PARALLEL,
            ));
            let _fillers = fill(&gateway, &engines[0], "l8s-d").await;
            let holders: Vec<_> = keys
                .iter()
                .map(|key| tokio::spawn(gateway.clone().handle(sized(key, padded.clone()))))
                .collect();
            tokio::time::timeout(Duration::from_secs(20), async {
                while waiting(&gateway, "engine-finance") < waiters {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the padded requests didn't wait for a slot");
            let held = (128 << 20) - gateway.body_budget.available_permits();
            assert!(held < 4 << 10, "{waiters} waiting hold {held} bytes");
            let sent = fields::check(Route::ChatCompletions, &padded)
                .unwrap()
                .body_for("");
            assert!(sent.capacity() > sent.len());
            assert_eq!(
                held,
                waiters * (sent.capacity() + NAME_ROOM + THINKING_ROOM),
                "{waiters} waiting hold their bodies' allocations"
            );
            let victim = tokio::spawn(gateway.clone().handle(chat(
                "l8s-b",
                "/v1/chat/completions",
                CHAT,
            )));
            let started = Instant::now();
            assert_eq!(answered(victim, &engines[1]).await, StatusCode::OK);
            assert!(started.elapsed() < Duration::from_secs(1));
            for holder in holders {
                holder.abort();
            }
        }
    }

    #[tokio::test]
    async fn requests_waiting_at_one_label_hold_at_most_a_quarter_and_the_next_is_told_to_retry() {
        let people: Vec<(String, String)> = (0..6)
            .map(|n| (format!("person-{n}"), format!("l8s-p{n}")))
            .collect();
        let keys: Vec<[&str; 1]> = people.iter().map(|(_, key)| [key.as_str()]).collect();
        let mut world_people: Vec<(&str, &str, &[&str])> = people
            .iter()
            .zip(&keys)
            .map(|((name, _), key)| (name.as_str(), "finance", key.as_slice()))
            .collect();
        world_people.push(("dave", "finance", &["l8s-d"]));
        world_people.push(("bob", "legal", &["l8s-b"]));
        let (control, engines) = world(&["finance", "legal"], &world_people, false);
        // Each person's real 200 KiB prompt: six would hold more than the whole budget.
        let budget: u32 = 1 << 20;
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            budget,
            IDLE,
            PARALLEL,
        ));
        let _fillers = fill(&gateway, &engines[0], "l8s-d").await;
        let prompt = format!(
            r#"{{"model":"Qwen3-0.6B","messages":[{{"role":"user","content":"{}"}}]}}"#,
            "a".repeat(200 << 10)
        );
        let first = tokio::spawn(gateway.clone().handle(sized(&people[0].1, prompt.clone())));
        tokio::time::timeout(Duration::from_secs(5), async {
            while waiting(&gateway, "engine-finance") < 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        for (_, key) in &people[1..] {
            let refused = tokio::time::timeout(
                Duration::from_secs(5),
                gateway.clone().handle(sized(key, prompt.clone())),
            )
            .await
            .expect("told at once")
            .unwrap();
            assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(refused.headers()[RETRY_AFTER], "1");
            let body = refused.into_body().collect().await.unwrap().to_bytes();
            let refusal: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(refusal["error"]["code"], "engine_busy");
        }
        assert_eq!(waiting(&gateway, "engine-finance"), 1);
        let held = budget as usize - gateway.body_budget.available_permits();
        assert!(held <= budget as usize / 4, "{held}");
        let victim = tokio::spawn(gateway.clone().handle(sized("l8s-b", prompt.clone())));
        assert_eq!(answered(victim, &engines[1]).await, StatusCode::OK);
        first.abort();
    }

    #[tokio::test]
    async fn an_upload_past_the_largest_body_is_refused_before_its_parts_are_read() {
        let (control, _sessions, engine) = control();
        let (gateway, _engine) = gateway_and_engine(control, engine);
        let upload = |length: Option<usize>, body: Bytes| {
            let mut request = Request::post("/v1/audio/transcriptions")
                .header(AUTHORIZATION, format!("Bearer {KEY}"))
                .header(CONTENT_TYPE, "multipart/form-data; boundary=b0");
            if let Some(length) = length {
                request = request.header(CONTENT_LENGTH, length);
            }
            request.body(Full::new(body)).unwrap()
        };
        let mut past =
            b"--b0\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\r\n"
                .to_vec();
        past.resize(MAX_BODY + 1, b'a');
        let past = Bytes::from(past);
        // Said up front, refused unread; sent without a length, refused once it passes the bound.
        for length in [Some(past.len()), None] {
            let response = gateway
                .clone()
                .handle(upload(length, past.clone()))
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::PAYLOAD_TOO_LARGE,
                "{length:?}"
            );
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let refusal: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(refusal["error"]["code"], "body_too_large");
        }
    }

    #[test]
    fn a_request_refused_before_it_opens_is_audited_under_its_key() {
        let logged = Captured::default();
        let seen = logged.clone();
        let _logging = log_json(move || seen.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let gateway = Arc::new(Gateway::new(
                control().0,
                Some("lemonade-key".to_owned()),
                ROOMY,
                IDLE,
                PARALLEL,
            ));
            let response = gateway
                .handle(
                    Request::post("/v1/chat/completions")
                        .header(AUTHORIZATION, format!("Bearer {KEY}"))
                        .body(Full::new(Bytes::from_static(
                            br#"{"model": "Qwen3-0.6B", "messages": [], "id_slot": 0}"#,
                        )))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        });
        let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
        let line = text
            .lines()
            .find(|line| line.contains("request_refused"))
            .unwrap_or_else(|| panic!("{text}"));
        assert!(line.contains(r#""l8s.reason":"operator_field""#), "{line}");
        assert!(line.contains(r#""l8s.decision":"forbid""#), "{line}");
        assert!(line.contains("gen_ai.conversation.id"), "{line}");
    }

    /// Asserts that what `logged` holds past its first `at` bytes has one audit line that
    /// forbids, for `code`, and moves `at` past it.
    pub(super) fn forbade_once(logged: &Captured, at: &mut usize, code: &str) {
        let text = logged.0.lock().unwrap().clone();
        let lines: Vec<Value> = String::from_utf8_lossy(&text[*at..])
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["fields"]["l8s.decision"] == "forbid")
            .collect();
        *at = text.len();
        assert_eq!(lines.len(), 1, "{code}: {lines:?}");
        assert_eq!(lines[0]["fields"]["l8s.reason"], code, "{lines:?}");
    }

    /// The code a refusal names, in the shape `OpenAI` clients parse or as a JSON-RPC error's message.
    pub(super) async fn refusal_code(response: Response<Body>) -> String {
        assert!(!response.status().is_success(), "{}", response.status());
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let refusal: Value = serde_json::from_slice(&body).unwrap();
        refusal["error"]["code"].as_str().map_or_else(
            || {
                refusal["error"]["message"]
                    .as_str()
                    .and_then(|m| m.split(':').next())
                    .unwrap()
                    .to_owned()
            },
            str::to_owned,
        )
    }

    #[test]
    fn every_refusal_after_the_key_check_writes_one_audit_line_naming_its_code() {
        let logged = Captured::default();
        let seen = logged.clone();
        let _logging = log_json(move || seen.clone());
        let mut walked = Vec::new();
        let mut at = 0;
        let mut check = |code: String, expected: &str| {
            assert_eq!(code, expected);
            forbade_once(&logged, &mut at, expected);
            walked.push(expected.to_owned());
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (control, _sessions, engine) = control();
            let engine = tokio::net::TcpListener::from_std(engine).unwrap();
            let gateway = Arc::new(Gateway::new(
                control.clone(),
                Some("lemonade-key".to_owned()),
                ROOMY,
                IDLE,
                PARALLEL,
            ));
            let send = |request| gateway.clone().handle(request);
            let path = "/v1/chat/completions";
            for (body, code) in [
                (
                    r#"{"model": "Qwen3-0.6B", "messages": [], "id_slot": 0}"#,
                    "operator_field",
                ),
                (r#"{"model": "#, "invalid_json"),
                (r#"{"messages": []}"#, "missing_model"),
                (r#"{"model": "Qwen 3", "messages": []}"#, "invalid_model"),
                (
                    r#"{"model": "Other", "messages": []}"#,
                    "no_deployment_for_label",
                ),
            ] {
                check(
                    refusal_code(send(chat(KEY, path, body)).await.unwrap()).await,
                    code,
                );
            }
            let past = Request::post(path)
                .header(AUTHORIZATION, format!("Bearer {KEY}"))
                .header(CONTENT_LENGTH, MAX_BODY + 1)
                .body(Full::new(Bytes::new()))
                .unwrap();
            check(
                refusal_code(send(past).await.unwrap()).await,
                "body_too_large",
            );
            let tools = Request::post("/mcp")
                .header(AUTHORIZATION, format!("Bearer {KEY}"))
                .body(Full::new(Bytes::from_static(b"{}")))
                .unwrap();
            check(
                refusal_code(send(tools).await.unwrap()).await,
                "tools_not_enabled",
            );

            // After the request opens, behind an engine whose one slot a request holds that it
            // never answers: admission full, the slot wait, and the waiting share.
            let one_slot = |control, budget, wait| {
                Arc::new(
                    Gateway::new(control, Some("lemonade-key".to_owned()), budget, IDLE, 1)
                        .with_waits(HEADERS_TIMEOUT, wait),
                )
            };
            let admitting = one_slot(control.clone(), ROOMY, SLOT_WAIT);
            let _running = fill(&admitting, &engine, KEY).await;
            let _waiting = queue(&admitting, (0..ENGINE_WAITING).map(|_| sized(KEY, CHAT))).await;
            let at_once = |gateway: &Arc<Gateway>, key: &str| {
                tokio::time::timeout(
                    Duration::from_secs(5),
                    gateway.clone().handle(sized(key, CHAT)),
                )
            };
            let refused = at_once(&admitting, KEY).await.expect("refused at once");
            check(refusal_code(refused.unwrap()).await, "engine_busy");
            let waited = one_slot(control, ROOMY, Duration::from_millis(100));
            let _running = fill(&waited, &engine, KEY).await;
            check(
                refusal_code(waited.clone().handle(sized(KEY, CHAT)).await.unwrap()).await,
                "engine_busy",
            );
            // A label's waiting requests may hold a quarter of the budget: 1 KiB, which one of
            // alice's longer prompts fills, so bob's waits for no slot.
            let (shared, engines) = world(
                &["finance"],
                &[("alice", "finance", &[KEY]), ("bob", "finance", &["l8s-b"])],
                false,
            );
            let shared = one_slot(shared, 4 << 10, SLOT_WAIT);
            let _running = fill(&shared, &engines[0], KEY).await;
            let prompt = format!(
                r#"{{"model":"Qwen3-0.6B","messages":[{{"role":"user","content":"{}"}}]}}"#,
                "a".repeat(1 << 10)
            );
            let _holder = queue(&shared, [sized(KEY, prompt)]).await;
            let refused = at_once(&shared, "l8s-b").await.expect("refused at once");
            check(refusal_code(refused.unwrap()).await, "engine_busy");
        });
        assert_eq!(walked.len(), 10, "{walked:?}");
    }

    #[test]
    fn every_refusal_of_a_session_beyond_its_clearance_or_at_an_unready_engine_writes_one_audit_line()
     {
        let logged = Captured::default();
        let seen = logged.clone();
        let _logging = log_json(move || seen.clone());
        let mut at = 0;
        let mut check = |code: String, expected: &str| {
            assert_eq!(code, expected);
            forbade_once(&logged, &mut at, expected);
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (control, mut sessions, _engine) = control();
            let gateway = Arc::new(Gateway::new(
                control,
                Some("lemonade-key".to_owned()),
                ROOMY,
                IDLE,
                PARALLEL,
            ));
            let send = |request| gateway.clone().handle(request);
            let path = "/v1/chat/completions";
            // A session beyond its person's clearance.
            let (_, mut beyond, ..) = objects(0);
            beyond.metadata.name = Some(String::from(KeyHash::of(OTHER_KEY)));
            beyond.metadata.uid = Some("uid-beyond".to_owned());
            beyond.spec.label = vec!["finance".to_owned(), "legal".to_owned()];
            sessions.apply_watcher_event(&watcher::Event::Apply(beyond));
            check(
                refusal_code(send(chat(OTHER_KEY, path, CHAT)).await.unwrap()).await,
                "label_exceeds_clearance",
            );
            let models = Request::get("/v1/models")
                .header(AUTHORIZATION, format!("Bearer {OTHER_KEY}"))
                .body(Full::new(Bytes::new()))
                .unwrap();
            check(
                refusal_code(send(models).await.unwrap()).await,
                "label_exceeds_clearance",
            );

            // An engine on a cordoned node.
            let (cordoned, _engines) = world(&["finance"], &[("bob", "finance", &[KEY])], true);
            let gateway = Arc::new(
                Gateway::new(
                    cordoned,
                    Some("lemonade-key".to_owned()),
                    ROOMY,
                    IDLE,
                    PARALLEL,
                )
                .with_hold(Duration::from_millis(100)),
            );
            check(
                refusal_code(gateway.handle(chat(KEY, path, CHAT)).await.unwrap()).await,
                "not_ready",
            );
        });
    }

    #[test]
    fn a_request_whose_session_closes_while_it_waits_for_a_slot_is_refused_in_the_audit() {
        let logged = Captured::default();
        let seen = logged.clone();
        let _logging = log_json(move || seen.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut at = 0;
        runtime.block_on(async {
            let (control, mut sessions, engine) = control();
            let engine = tokio::net::TcpListener::from_std(engine).unwrap();
            let gateway = Arc::new(Gateway::new(
                control,
                Some("lemonade-key".to_owned()),
                ROOMY,
                IDLE,
                1,
            ));
            // Another of alice's sessions holds the engine's one slot.
            let (_, mut other, ..) = objects(0);
            other.metadata.name = Some(String::from(KeyHash::of(OTHER_KEY)));
            other.metadata.uid = Some("uid-other-session".to_owned());
            sessions.apply_watcher_event(&watcher::Event::Apply(other));
            let (holder, socket) = fill(&gateway, &engine, OTHER_KEY).await.remove(0);
            let call = queue(&gateway, [sized(KEY, CHAT)]).await.remove(0);
            sessions.apply_watcher_event(&watcher::Event::Delete(objects(0).1));
            answer(holder, socket).await;
            let response = call.await.unwrap().unwrap();
            assert_eq!(refusal_code(response).await, "invalid_api_key");
        });
        let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
        let refused: Vec<Value> = text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["fields"]["l8s.reason"] == "session_closed")
            .collect();
        assert_eq!(refused.len(), 1, "{text}");
        assert_eq!(
            refused[0]["fields"]["l8s.deployment"], "engine-finance",
            "it names the engine it waited for: {text}"
        );
        forbade_once(&logged, &mut at, "session_closed");
    }

    #[test]
    fn every_refusal_after_a_wait_for_a_body_or_the_budget_writes_one_audit_line_naming_its_code() {
        let logged = Captured::default();
        let seen = logged.clone();
        let _logging = log_json(move || seen.clone());
        let mut at = 0;
        let mut check = |code: String, expected: &str| {
            assert_eq!(code, expected);
            forbade_once(&logged, &mut at, expected);
        };
        let paused = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        paused.block_on(async {
            let (control, engines) = world(
                &["finance"],
                &[("alice", "finance", &[KEY]), ("bob", "finance", &["l8s-b"])],
                false,
            );
            let gateway = Arc::new(Gateway::new(
                control,
                Some("lemonade-key".to_owned()),
                128,
                IDLE,
                1,
            ));
            let stalled = |key: &str| {
                Request::post("/v1/chat/completions")
                    .header(AUTHORIZATION, format!("Bearer {key}"))
                    .header(CONTENT_LENGTH, 10)
                    .body(StreamBody::new(stream::pending::<
                        Result<Frame<Bytes>, Infallible>,
                    >()))
                    .unwrap()
            };
            check(
                refusal_code(gateway.clone().handle(stalled(KEY)).await.unwrap()).await,
                "body_timeout",
            );
            // Waiting for the engine's one slot, a request of 64 bytes or more holds alice's
            // share, a quarter, and the whole budget, which it took to read.
            let _running = fill(&gateway, &engines[0], "l8s-b").await;
            let _holder = queue(&gateway, [sized(KEY, LONG_CHAT)]).await;
            check(
                refusal_code(gateway.clone().handle(stalled(KEY)).await.unwrap()).await,
                "user_bodies_busy",
            );
            check(
                refusal_code(gateway.clone().handle(stalled("l8s-b")).await.unwrap()).await,
                "gateway_busy",
            );
        });
    }

    fn chat(key: &str, path: &str, body: &'static str) -> Request<Full<Bytes>> {
        Request::post(path)
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .body(Full::new(Bytes::from_static(body.as_bytes())))
            .unwrap()
    }

    const CHAT: &str = r#"{"model": "Qwen3-0.6B", "messages": []}"#;
    /// A chat request of at least 64 bytes, which takes a budget of 128 whole while it's read.
    const LONG_CHAT: &str =
        r#"{"model": "Qwen3-0.6B", "messages": [{"role": "user", "content": "hello"}]}"#;

    async fn retry_after(
        gateway: &Arc<Gateway>,
        request: Request<Full<Bytes>>,
    ) -> (StatusCode, Option<String>) {
        let response = gateway.clone().handle(request).await.unwrap();
        let after = response
            .headers()
            .get(RETRY_AFTER)
            .map(|v| v.to_str().unwrap().to_owned());
        (response.status(), after)
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_engine_says_to_retry_in_1_second_in_both_shapes() {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let _running = fill(&gateway, &engine, KEY).await;
        let _waiting = queue(&gateway, (0..ENGINE_WAITING).map(|_| sized(KEY, CHAT))).await;
        for path in ["/v1/chat/completions", "/v1/messages"] {
            let (status, after) = retry_after(&gateway, chat(KEY, path, CHAT)).await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{path}");
            assert_eq!(after.as_deref(), Some("1"), "{path}");
        }
        let response = gateway
            .clone()
            .handle(chat(KEY, "/v1/chat/completions", CHAT))
            .await
            .unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let refusal: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            refusal["error"]["message"],
            "every engine serving Qwen3-0.6B at this key's label is full: each has all its slots running and 32 more waiting; try again shortly"
        );
        assert_eq!(refusal["error"]["code"], "engine_busy");
    }

    #[tokio::test(start_paused = true)]
    async fn a_gateway_holding_its_byte_budget_says_to_retry_in_1_second() {
        let (control, engines) = world(
            &["finance"],
            &[("alice", "finance", &[KEY]), ("bob", "finance", &["l8s-b"])],
            false,
        );
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            128,
            IDLE,
            1,
        ));
        // Waiting for the engine's one slot, alice's request holds the whole budget it took to read.
        let _running = fill(&gateway, &engines[0], KEY).await;
        let _holder = queue(&gateway, [sized(KEY, LONG_CHAT)]).await;
        let waiting = Request::post("/v1/chat/completions")
            .header(AUTHORIZATION, "Bearer l8s-b")
            .header(CONTENT_LENGTH, 10)
            .body(Full::new(Bytes::from_static(b"0123456789")))
            .unwrap();
        let (status, after) = retry_after(&gateway, waiting).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(after.as_deref(), Some("1"));
    }

    #[tokio::test]
    async fn an_unready_gateway_says_to_retry_in_5_seconds_and_other_refusals_say_nothing() {
        let unready = Arc::new(Gateway::new(
            unlisted(),
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        for path in ["/v1/chat/completions", "/v1/messages"] {
            let (status, after) = retry_after(&unready, chat(KEY, path, CHAT)).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
            assert_eq!(after.as_deref(), Some("5"), "{path}");
        }
        let gateway = Arc::new(Gateway::new(
            control().0,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        for (key, body, status) in [
            (KEY, r#"{"messages": []}"#, StatusCode::BAD_REQUEST),
            ("l8s-unknown", CHAT, StatusCode::UNAUTHORIZED),
        ] {
            let (got, after) = retry_after(&gateway, chat(key, "/v1/chat/completions", body)).await;
            assert_eq!(got, status);
            assert_eq!(after, None);
        }
    }

    #[test]
    fn a_request_still_open_when_the_runtime_stops_is_audited_before_the_log_closes() {
        let captured = Captured::default();
        let (writer, flush) = tracing_appender::non_blocking::NonBlockingBuilder::default()
            .lossy(false)
            .finish(captured.clone());
        let _logging = log_json(writer);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (control, _sessions, _engine) = runtime.block_on(async { control() });
        let opened = control
            .open_request(
                &KeyHash::of(KEY),
                Some(&Name::new("Qwen3-0.6B").unwrap()),
                None,
            )
            .unwrap();
        let guard = Opened {
            control: control.clone(),
            key: KeyHash::of(KEY),
            request: opened.request,
            open: true,
        };
        crate::run_to_end(runtime, flush, async move {
            tokio::spawn(async move {
                let _held = guard;
                std::future::pending::<()>().await;
            });
        });
        let logged = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        assert!(logged.contains("request_failed"), "{logged}");
    }

    #[tokio::test]
    async fn an_answer_is_whole_at_its_last_frame_though_nothing_polls_past_it() {
        let (mut body, ends) = tracked(Full::new(Bytes::from_static(b"data: [DONE]\n\n")));
        assert!(matches!(body.frame().await, Some(Ok(_))));
        assert_eq!(*ends.lock().unwrap(), [true]);
        assert!(body.frame().await.is_none());
        drop(body);
        assert_eq!(*ends.lock().unwrap(), [true]);
    }

    #[tokio::test]
    async fn an_empty_answer_is_not_whole() {
        let (mut body, ends) = tracked(Empty::<Bytes>::new());
        assert!(!http_body::Body::is_end_stream(&body));
        assert!(matches!(body.frame().await, Some(Err(_))));
        assert_eq!(*ends.lock().unwrap(), [false]);
    }

    #[tokio::test]
    async fn an_answer_that_ends_without_saying_so_ahead_is_whole_at_its_end() {
        let frames = stream::iter(
            [&b"data: {\"n\": 1}\n\n"[..], b"data: [DONE]\n\n"]
                .map(|text| Ok::<_, Infallible>(Frame::data(Bytes::from_static(text)))),
        );
        let (mut body, ends) = tracked(StreamBody::new(frames));
        assert!(matches!(body.frame().await, Some(Ok(_))));
        assert!(matches!(body.frame().await, Some(Ok(_))));
        assert!(ends.lock().unwrap().is_empty());
        assert!(body.frame().await.is_none());
        assert_eq!(*ends.lock().unwrap(), [true]);
    }

    #[tokio::test]
    async fn an_answer_is_whole_only_if_its_last_event_ends_it_and_cut_unless_one_ends_it_or_reports_an_error()
     {
        let message_start = r#"event: message_start
data: {"type":"message_start","message":{"content":[]}}

"#;
        // By its frames: whether the answer is whole, and whether its client sees it cut.
        for (frames, whole, cut) in [
            (vec!["data: {}\n\n", "data: [DO", "NE]\n\n"], true, false),
            (vec!["data: [DONE]\r\n\r\n: ping\n\n"], true, false),
            (
                vec![
                    message_start,
                    "event: message_st",
                    "op\ndata: {\"type\":\"message_stop\"}\n\n",
                ],
                true,
                false,
            ),
            (vec!["data: {}\n\n"], false, true),
            (
                vec!["data: {\"error\":{\"message\":\"failed\"}}\n\n"],
                false,
                false,
            ),
            (
                vec![
                    message_start,
                    "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\"}}\n\n",
                ],
                false,
                false,
            ),
            (
                vec!["data: {\"error\":{\"message\":\"failed\"}}\n\ndata: {}\n\n"],
                false,
                true,
            ),
            (vec!["data: [DONE]\n\ndata: {}\n\n"], false, true),
            (vec!["data: [DONE]\n\ndata: {}\n"], true, false),
            (vec!["data: {}\n\ndata: [DONE]\n"], false, true),
            (vec!["event: response.completed\ndata: {}\n\n"], true, false),
            (
                vec!["event: response.incomplete\ndata: {}\n\n"],
                true,
                false,
            ),
            (
                vec!["event: response.output_text.delta\ndata: {}\n\n"],
                false,
                true,
            ),
        ] {
            let stream = stream::iter(
                frames
                    .clone()
                    .into_iter()
                    .map(|text| Ok::<_, Infallible>(Frame::data(Bytes::from(text)))),
            );
            let (body, ends) = tracked(StreamBody::new(stream));
            assert_eq!(body.collect().await.is_err(), cut, "{frames:?}");
            assert_eq!(*ends.lock().unwrap(), [whole], "{frames:?}");
        }
    }

    #[tokio::test]
    async fn each_streamed_line_goes_on_once_whole_with_the_clients_model_and_all_else_as_it_came()
    {
        for (frames, out, whole) in [
            (
                vec![
                    "data: {\"model\":\"user.",
                    "engine-finance\",\"choices\":[]}\r\n",
                    "\r\n: ping\n\ndata: [DO",
                    "NE]\n\n",
                ],
                vec![
                    "data: {\"model\":\"Qwen3-0.6B\",\"choices\":[]}\r\n",
                    "\r\n: ping\n\n",
                    "data: [DONE]\n\n",
                ],
                true,
            ),
            (
                vec!["data:{\"model\":\"user.engine-finance\"}\n\ndata:{\"choi"],
                vec!["data:{\"model\":\"Qwen3-0.6B\"}\n\n"],
                false,
            ),
            (
                vec!["data: {\"model\":\"user.engine-finance\"}"],
                vec!["data: {\"model\":\"Qwen3-0.6B\"}"],
                false,
            ),
        ] {
            let stream = stream::iter(
                frames
                    .clone()
                    .into_iter()
                    .map(|text| Ok::<_, Infallible>(Frame::data(Bytes::from(text)))),
            );
            let (mut body, ends) = tracked(StreamBody::new(stream));
            let mut received = Vec::new();
            let mut cut = false;
            while let Some(frame) = body.frame().await {
                let Ok(frame) = frame else {
                    cut = true;
                    break;
                };
                received.push(String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap());
            }
            assert_eq!(received, out, "{frames:?}");
            assert_eq!(cut, !whole, "{frames:?}");
            assert_eq!(*ends.lock().unwrap(), [whole], "{frames:?}");
        }
        let long = Bytes::from(vec![b'x'; MAX_ANSWER + 1]);
        let (mut body, ends) = tracked(StreamBody::new(stream::iter([Ok::<_, Infallible>(
            Frame::data(long),
        )])));
        assert!(matches!(body.frame().await, Some(Err(_))));
        assert_eq!(*ends.lock().unwrap(), [false]);
    }

    #[test]
    fn a_carriage_return_ends_a_streamed_line_as_a_line_feed_does() {
        for (chunks, out) in [
            (
                vec![
                    "data: {\"model\":\"user.engine-finance\",\"usage\":{\"prompt_tokens\":3}}\rdata: [DONE]\r\r",
                ],
                "data: {\"model\":\"Qwen3-0.6B\",\"usage\":{\"prompt_tokens\":3}}\rdata: [DONE]\r\r",
            ),
            (
                vec![
                    "data: {\"model\":\"user.engine-finance\",\"usage\":{\"prompt_tokens\":3}}\r",
                    "\ndata: [DONE]\r",
                    "\n\r",
                    "\n",
                ],
                "data: {\"model\":\"Qwen3-0.6B\",\"usage\":{\"prompt_tokens\":3}}\r\ndata: [DONE]\r\n\r\n",
            ),
        ] {
            let mut events = Events::new("Qwen3-0.6B".to_owned());
            let mut passed = Vec::new();
            for chunk in &chunks {
                passed.extend(events.read(chunk.as_bytes()).unwrap());
            }
            passed.extend(events.rest());
            assert_eq!(String::from_utf8(passed).unwrap(), out, "{chunks:?}");
            assert!(events.ended, "{chunks:?}");
            assert_eq!(events.usage.prompt, Some(3), "{chunks:?}");
        }
    }

    #[tokio::test]
    async fn an_answer_the_client_leaves_before_its_end_is_not_whole() {
        let first = Ok::<_, Infallible>(Frame::data(Bytes::from_static(b"data: {\"n\": 1}\n\n")));
        let frames = stream::iter([first]).chain(stream::pending());
        let (mut body, ends) = tracked(StreamBody::new(frames));
        assert!(matches!(body.frame().await, Some(Ok(_))));
        assert!(ends.lock().unwrap().is_empty());
        drop(body);
        assert_eq!(*ends.lock().unwrap(), [false]);
    }

    /// Waits until `ends` holds an end, for at most 5 s.
    async fn ended(ends: &Arc<StdMutex<Vec<bool>>>) -> Vec<bool> {
        for _ in 0..500 {
            if !ends.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        ends.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn a_pumped_answer_ends_with_its_engine_though_its_client_has_read_none_of_it() {
        let (body, ends) = tracked(Full::new(Bytes::from_static(
            b"data: {\"n\": 1}\n\ndata: [DONE]\n\n",
        )));
        let unread = pumped(body, ());
        assert_eq!(ended(&ends).await, [true], "ended, with nothing read");
        let read = unread.collect().await.unwrap().to_bytes();
        assert_eq!(
            read,
            Bytes::from_static(b"data: {\"n\": 1}\n\ndata: [DONE]\n\n")
        );
    }

    #[tokio::test]
    async fn a_pumped_piece_holds_no_more_memory_than_its_length_though_its_event_shrank() {
        let mut event = br#"data: {"choices": [], "timings": {"x": ""#.to_vec();
        event.resize(event.len() + (4 << 20), b'a');
        event.extend_from_slice(b"\"}}\n\n");
        let (body, _ends) = tracked(Full::new(Bytes::from(event)));
        let mut unread = pumped(body, ());
        let data = unread.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(data, Bytes::from_static(b"data: {\"choices\":[]}\n\n"));
        let held = data.try_into_mut().unwrap().capacity();
        assert_eq!(held, 22, "a piece of 22 bytes holds {held}");
    }

    #[tokio::test]
    async fn a_pumped_answer_longer_than_the_tail_ends_only_as_its_client_reads_it() {
        let line = |fill: u8| {
            let mut event = b"data: {\"x\": \"".to_vec();
            event.resize(TAIL, fill);
            event.extend_from_slice(b"\"}\n\n");
            Ok::<_, Infallible>(Frame::data(Bytes::from(event)))
        };
        let done = Ok(Frame::data(Bytes::from_static(b"data: [DONE]\n\n")));
        let (body, ends) = tracked(StreamBody::new(stream::iter([
            line(b'a'),
            line(b'b'),
            done,
        ])));
        let mut unread = pumped(body, ());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(ends.lock().unwrap().is_empty(), "the rest waits for room");
        let mut read = Vec::new();
        while let Some(frame) = unread.frame().await {
            let data = frame.unwrap().into_data().unwrap();
            assert!(data.len() <= TAIL, "{}", data.len());
            read.extend_from_slice(&data);
        }
        assert_eq!(ended(&ends).await, [true]);
        assert!(read.ends_with(b"data: [DONE]\n\n"));
    }

    #[tokio::test]
    async fn an_engines_slot_comes_back_only_once_at_most_the_tail_of_its_answer_waits_unread() {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let request = Request::post("/v1/responses")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Full::new(Bytes::from_static(
                br#"{"model": "Qwen3-0.6B", "input": "hi", "stream": true}"#,
            )))
            .unwrap();
        let call = tokio::spawn(gateway.clone().handle(request));
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        // A Responses stream's last event repeats the whole answer, on one line.
        let mut completed =
            br#"data: {"type":"response.completed","response":{"output_text":""#.to_vec();
        completed.resize(4 * TAIL, b'a');
        completed.extend_from_slice(b"\"}}\n\ndata: [DONE]\n\n");
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n",
            completed.len()
        );
        socket.write_all(head.as_bytes()).await.unwrap();
        socket.write_all(&completed).await.unwrap();
        drop(socket);
        let mut unread = call.await.unwrap().unwrap().into_body();
        let running = gateway.engines.lock()["engine-finance"].1.clone();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            running.available_permits(),
            PARALLEL - 1,
            "the slot came back with {} bytes unread",
            completed.len()
        );
        let mut read = 0;
        while let Some(frame) = unread.frame().await {
            let data = frame.unwrap().into_data().unwrap();
            assert!(data.len() <= TAIL, "a piece of {} bytes", data.len());
            read += data.len();
        }
        assert!(read >= completed.len() - 64, "{read}");
        for _ in 0..500 {
            if running.available_permits() == PARALLEL {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(running.available_permits(), PARALLEL);
    }

    #[tokio::test]
    async fn a_pumped_answer_whose_client_leaves_ends_at_once_as_not_whole() {
        let first = Ok::<_, Infallible>(Frame::data(Bytes::from_static(b"data: {\"n\": 1}\n\n")));
        let frames = stream::iter([first]).chain(stream::pending());
        let (body, ends) = tracked(StreamBody::new(frames));
        let mut unread = pumped(body, ());
        assert!(unread.frame().await.is_some());
        drop(unread);
        assert_eq!(ended(&ends).await, [false]);
    }

    /// The gateway behind `serve_tls` on a free port of 127.0.0.1, with the CLI's test
    /// certificate and `stall` as its write timeout, a client that trusts it, and the shutdown its
    /// connection watches.
    async fn front_door(
        gateway: &Arc<Gateway>,
        stall: Duration,
    ) -> (
        std::net::SocketAddr,
        tokio_rustls::TlsConnector,
        hyper_util::server::graceful::GracefulShutdown,
    ) {
        let fixtures =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../cli/tests/fixtures");
        let certificate =
            crate::tls::Reloading::new(fixtures.join("gateway.pem"), fixtures.join("gateway.key"))
                .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(certificate.server_config().unwrap());
        let front = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = front.local_addr().unwrap();
        let graceful = hyper_util::server::graceful::GracefulShutdown::new();
        let watcher = graceful.watcher();
        let serving = Arc::clone(gateway);
        tokio::spawn(async move {
            let (stream, _) = front.accept().await.unwrap();
            crate::serve_tls(stream, stall, &acceptor, serving, watcher).await;
        });
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(
                rustls::pki_types::CertificateDer::from_pem_file(fixtures.join("gateway.pem"))
                    .unwrap(),
            )
            .unwrap();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
        ));
        (address, connector, graceful)
    }

    #[tokio::test(start_paused = true)]
    async fn the_readmes_hello_is_answered_after_a_slow_load_in_many_small_writes() {
        let (control, _sessions, engine) = control();
        let engine = tokio::net::TcpListener::from_std(engine).unwrap();
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let (address, connector, _graceful) = front_door(&gateway, IDLE).await;
        let mut client = connector
            .connect(
                rustls::pki_types::ServerName::try_from("localhost").unwrap(),
                tokio::net::TcpStream::connect(address).await.unwrap(),
            )
            .await
            .unwrap();
        // As Windows PowerShell's Set-Content writes hello.json, with CRLF, and curl.exe sends it.
        let body = "{\"model\": \"Qwen3-0.6B\", \"messages\": [{\"role\": \"user\", \"content\": \"Hello\"}]}\r\n";
        client
            .write_all(
                format!(
                    "POST /v1/chat/completions HTTP/1.1\r\nHost: localhost:13308\r\nUser-Agent: curl/8.13.0\r\nAccept: */*\r\nAuthorization: Bearer {KEY}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        // Lemonade loads the model before it answers, then sends its answer a few bytes at a time.
        tokio::time::sleep(Duration::from_secs(300)).await;
        let answer = r#"{"model":"x","object":"chat.completion","choices":[{"message":{"role":"assistant","content":"Hello!"}}],"timings":{"cache_n":0}}"#;
        let whole = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
            answer.len()
        );
        for piece in whole.as_bytes().chunks(7) {
            socket.write_all(piece).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let mut given = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let n = client.read(&mut buffer).await.unwrap();
            given.extend_from_slice(&buffer[..n]);
            if n == 0 || given.ends_with(b"}") {
                break;
            }
        }
        let given = String::from_utf8(given).unwrap();
        assert!(given.starts_with("HTTP/1.1 200 OK\r\n"), "{given}");
        assert!(given.contains(r#""object":"chat.completion""#), "{given}");
        assert!(!given.contains("cache_n"), "{given}");
    }

    #[test]
    fn a_header_line_that_isnt_http_is_answered_with_an_empty_400_and_logged_at_warn_with_why() {
        let logged = Captured::default();
        let seen = logged.clone();
        let _logging = log_json(move || seen.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            // A carriage return left at the key's end, and a UTF-8 byte order mark before the line.
            for header in [
                format!("Authorization: Bearer {KEY}\r\r\n"),
                format!("\u{feff}Authorization: Bearer {KEY}\r\n"),
            ] {
                let (control, _sessions, _engine) = control();
                let gateway = Arc::new(Gateway::new(
                    control,
                    Some("lemonade-key".to_owned()),
                    ROOMY,
                    IDLE,
                    PARALLEL,
                ));
                let (address, connector, _graceful) = front_door(&gateway, IDLE).await;
                let mut client = connector
                    .connect(
                        rustls::pki_types::ServerName::try_from("localhost").unwrap(),
                        tokio::net::TcpStream::connect(address).await.unwrap(),
                    )
                    .await
                    .unwrap();
                let body = r#"{"model": "Qwen3-0.6B", "messages": []}"#;
                client
                    .write_all(
                        format!(
                            "POST /v1/chat/completions HTTP/1.1\r\nHost: localhost:13308\r\n{header}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                let mut given = Vec::new();
                client.read_to_end(&mut given).await.unwrap();
                let given = String::from_utf8(given).unwrap();
                assert!(
                    given.starts_with("HTTP/1.1 400 Bad Request\r\n")
                        && given.contains("\r\nconnection: close\r\n")
                        && given.contains("\r\ncontent-length: 0\r\n")
                        && given.ends_with("\r\n\r\n"),
                    "{given}"
                );
            }
            for _ in 0..100 {
                let lines = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
                if lines.lines().count() >= 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let lines = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
        assert!(!lines.contains(KEY), "{lines}");
        let warned: Vec<Value> = lines
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .filter(|line: &Value| line["level"] == "WARN")
            .collect();
        assert_eq!(warned.len(), 2, "{lines}");
        for line in warned {
            assert_eq!(
                line["fields"]["error"], "invalid HTTP header parsed",
                "{line}"
            );
        }
    }

    #[tokio::test]
    async fn a_client_that_stops_reading_a_stream_loses_its_connection_and_its_engines_slot() {
        let (control, _sessions, engine) = control();
        let engine = tokio::net::TcpListener::from_std(engine).unwrap();
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            1,
        ));
        let stall = Duration::from_secs(1);
        let (address, connector, graceful) = front_door(&gateway, stall).await;
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(4096).unwrap();
        let mut client = connector
            .connect(
                rustls::pki_types::ServerName::try_from("localhost").unwrap(),
                socket.connect(address).await.unwrap(),
            )
            .await
            .unwrap();
        let body = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#;
        client
            .write_all(
                format!(
                    "POST /v1/chat/completions HTTP/1.1\r\nhost: gateway\r\nauthorization: Bearer {KEY}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        // The engine streams without end, far past every buffer; the client reads none of it.
        let (mut streaming, _) = engine.accept().await.unwrap();
        received(&mut streaming).await;
        let engine_wrote = tokio::spawn(async move {
            let event = format!(
                "data: {{\"choices\": [{{\"delta\": {{\"content\": \"{}\"}}}}]}}\n\n",
                "x".repeat(200)
            );
            let mut written = streaming
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")
                .await
                .map(|()| 0usize);
            while let Ok(bytes) = written {
                written = streaming
                    .write_all(event.as_bytes())
                    .await
                    .map(|()| bytes + event.len());
            }
            written.unwrap_err()
        });
        let started = Instant::now();
        let next = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(10), engine.accept())
            .await
            .expect("the engine's one slot never freed")
            .unwrap();
        let waited = started.elapsed();
        assert!(waited >= stall && waited < stall * 5, "{waited:?}");
        received(&mut socket).await;
        answer(next, socket).await;
        let mut rest = Vec::new();
        let read =
            tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut rest)).await;
        assert!(read.is_ok(), "the gateway closed the connection");
        engine_wrote.await.unwrap();
        drop(graceful);
    }

    #[tokio::test]
    async fn a_streamed_answer_gives_back_its_slot_when_its_engine_ends_though_its_client_reads_none()
     {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let request = Request::post("/v1/chat/completions")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Full::new(Bytes::from_static(
                br#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#,
            )))
            .unwrap();
        let call = tokio::spawn(gateway.clone().handle(request));
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        let answer = "data: {\"choices\": [{\"delta\": {\"content\": \"4\"}}]}\n\ndata: [DONE]\n\n";
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let _unread = call.await.unwrap().unwrap();
        let running = gateway.engines.lock()["engine-finance"].1.clone();
        for _ in 0..500 {
            if running.available_permits() == PARALLEL {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(running.available_permits(), PARALLEL, "the slot is held");
    }

    #[test]
    fn an_engine_that_fails_a_request_ends_it_as_failed_with_no_refusal_line() {
        let logged = Captured::default();
        let seen = logged.clone();
        let _logging = log_json(move || seen.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            for (answer, code) in [
                (
                    Some("HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\n\r\n"),
                    "engine_misconfigured",
                ),
                (None, "engine_unreachable"),
            ] {
                let (control, _sessions, engine) = control();
                let (gateway, engine) = gateway_and_engine(control, engine);
                let call = tokio::spawn(gateway.handle(chat(KEY, "/v1/chat/completions", CHAT)));
                let (mut socket, _) = engine.accept().await.unwrap();
                received(&mut socket).await;
                match answer {
                    Some(answer) => socket.write_all(answer.as_bytes()).await.unwrap(),
                    None => drop(socket),
                }
                let response = call.await.unwrap().unwrap();
                assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
                assert_eq!(refusal_code(response).await, code);
            }
        });
        let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect();
        let count = |action: &str| {
            lines
                .iter()
                .filter(|l| l["fields"]["l8s.action"] == action)
                .count()
        };
        assert_eq!(count("request_failed"), 2, "{text}");
        assert_eq!(count("request_refused"), 0, "{text}");
        assert!(
            lines
                .iter()
                .all(|l| l["fields"]["l8s.decision"] != "forbid"),
            "{text}"
        );
    }

    #[test]
    fn an_answer_streaming_an_error_reaches_its_client_whole_and_ends_failed_with_its_kind() {
        let logged = Captured::default();
        let seen = logged.clone();
        let _logging = log_json(move || seen.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // As Lemonade ends a stream when it stops, its watchdog resets, or llama-server refuses it.
        let answers = [
            (
                "/v1/chat/completions",
                "200 OK",
                "data: {\"choices\":[{\"delta\":{\"content\":\"4\"}}]}\n\ndata: {\"error\":{\"code\":503,\"message\":\"server is shutting down\",\"type\":\"unavailable_error\"}}\n\ndata: [DONE]\n\n",
                "unavailable_error",
            ),
            (
                "/v1/chat/completions",
                "200 OK",
                "data: {\"error\":{\"code\":400,\"message\":\"unsupported content[].type\",\"status_code\":400,\"type\":\"invalid_request_error\"}}\n\n",
                "invalid_request_error",
            ),
            (
                "/v1/chat/completions",
                "500 Internal Server Error",
                "data: {\"error\":{\"code\":500,\"message\":\"failed\",\"type\":\"server_error\"}}\n\ndata: [DONE]\n\n",
                "server_error",
            ),
            (
                "/v1/messages",
                "200 OK",
                "event: error\ndata: {\"error\":{\"message\":\"llama-server was unresponsive\",\"type\":\"api_error\"},\"type\":\"error\"}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                "api_error",
            ),
            (
                "/v1/responses",
                "200 OK",
                "event: error\ndata: {\"type\":\"error\",\"code\":\"server_error\",\"message\":\"server is shutting down\"}\n\ndata: [DONE]\n\n",
                "server_error",
            ),
            (
                "/v1/responses",
                "200 OK",
                "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"failed\"}}}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"error\":null}}\n\n",
                "server_error",
            ),
            (
                "/v1/responses",
                "200 OK",
                "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"failed\"}}}\n\n",
                "server_error",
            ),
        ];
        runtime.block_on(async {
            for (path, status, answer, _) in answers {
                let (control, _sessions, engine) = control();
                let (gateway, engine) = gateway_and_engine(control, engine);
                let body = r#"{"model": "Qwen3-0.6B", "input": "hi", "messages": [], "stream": true}"#;
                let call = tokio::spawn(gateway.handle(chat(KEY, path, body)));
                let (mut socket, _) = engine.accept().await.unwrap();
                received(&mut socket).await;
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{answer}\r\n0\r\n\r\n",
                            answer.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                let response = call.await.unwrap().unwrap();
                let body = response.into_body().collect().await.unwrap().to_bytes();
                let body = String::from_utf8_lossy(&body)
                    .replace(std::str::from_utf8(PING).unwrap(), "");
                assert_eq!(body, answer, "{path}");
            }
        });
        let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
        let ended: Vec<(Value, Value)> = text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .map(|l| {
                (
                    l["fields"]["l8s.action"].clone(),
                    l["fields"]["error.type"].clone(),
                )
            })
            .filter(|(action, _)| action == "request_completed" || action == "request_failed")
            .collect();
        let expected: Vec<(Value, Value)> = answers
            .iter()
            .map(|(_, _, _, kind)| (json!("request_failed"), json!(kind)))
            .collect();
        assert_eq!(ended, expected, "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_person_reads_at_most_16_bodies_at_once_across_their_keys() {
        let (control, _sessions, _models, _engines) = hosts(2);
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let stalled = |key: &str| {
            Request::post("/v1/chat/completions")
                .header(AUTHORIZATION, format!("Bearer {key}"))
                .header(CONTENT_LENGTH, 10)
                .body(StreamBody::new(stream::pending::<
                    Result<Frame<Bytes>, Infallible>,
                >()))
                .unwrap()
        };
        let reading: Vec<_> = (0..16)
            .map(|n| {
                let key = if n % 2 == 0 { KEY } else { OTHER_KEY };
                tokio::spawn(gateway.clone().handle(stalled(key)))
            })
            .collect();
        tokio::task::yield_now().await;
        let past = gateway.clone().handle(stalled(KEY)).await.unwrap();
        assert_eq!(refusal_code(past).await, "user_bodies_busy");
        for read in reading {
            let timed_out = read.await.unwrap().unwrap();
            assert_eq!(refusal_code(timed_out).await, "body_timeout");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_persons_share_stays_while_their_bodies_are_read_and_goes_once_none_is() {
        let (control, _engines) = world(
            &["finance"],
            &[
                ("alice", "finance", &["l8s-a"]),
                ("bob", "finance", &["l8s-b"]),
            ],
            false,
        );
        let gateway = Arc::new(Gateway::new(
            control,
            Some("lemonade-key".to_owned()),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let stalled = |key: &str| {
            Request::post("/v1/chat/completions")
                .header(AUTHORIZATION, format!("Bearer {key}"))
                .header(CONTENT_LENGTH, 10)
                .body(StreamBody::new(stream::pending::<
                    Result<Frame<Bytes>, Infallible>,
                >()))
                .unwrap()
        };
        let alice = tokio::spawn(gateway.clone().handle(stalled("l8s-a")));
        tokio::task::yield_now().await;
        let bob = tokio::spawn(gateway.clone().handle(stalled("l8s-b")));
        tokio::task::yield_now().await;
        assert_eq!(
            gateway.user_shares.lock().len(),
            2,
            "alice's read holds hers"
        );
        for read in [alice, bob] {
            let timed_out = read.await.unwrap().unwrap();
            assert_eq!(refusal_code(timed_out).await, "body_timeout");
        }
        let again = tokio::spawn(gateway.clone().handle(stalled("l8s-b")));
        tokio::task::yield_now().await;
        assert_eq!(
            gateway.user_shares.lock().len(),
            1,
            "alice's share went once nothing held it"
        );
        again.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_labels_waiting_requests_hold_their_own_share_whatever_another_label_holds() {
        let (control, engines) = world(
            &["finance", "legal"],
            &[
                ("alice", "finance", &["l8s-a"]),
                ("dave", "finance", &["l8s-d"]),
                ("bob", "legal", &["l8s-b"]),
            ],
            false,
        );
        let gateway = Arc::new(
            Gateway::new(control, Some("lemonade-key".to_owned()), 1 << 20, IDLE, 1)
                .with_waits(HEADERS_TIMEOUT, Duration::from_millis(200)),
        );
        let _finance = fill(&gateway, &engines[0], "l8s-d").await;
        let _legal = fill(&gateway, &engines[1], "l8s-b").await;
        // Alice's 300 KiB prompt, waiting, holds all of finance's quarter of the budget.
        let prompt = format!(
            r#"{{"model":"Qwen3-0.6B","messages":[{{"role":"user","content":"{}"}}]}}"#,
            "a".repeat(300 << 10)
        );
        let alice = queue(&gateway, [sized("l8s-a", prompt)]).await;
        let full = gateway.clone().handle(sized("l8s-d", CHAT)).await.unwrap();
        let body = full.into_body().collect().await.unwrap().to_bytes();
        let refusal: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            refusal["error"]["message"],
            "the requests waiting for engines at this key's label hold all the memory they may; try again shortly"
        );
        let response = gateway.clone().handle(sized("l8s-b", CHAT)).await.unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let refusal: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(refusal["error"]["code"], "engine_busy");
        assert!(
            refusal["error"]["message"]
                .as_str()
                .unwrap()
                .contains("stayed full"),
            "it waited for a slot, in its own label's share: {refusal}"
        );
        // Once nothing waits at finance, its share goes as the next request waits.
        for call in alice {
            let waited = call.await.unwrap().unwrap();
            assert_eq!(refusal_code(waited).await, "engine_busy");
        }
        gateway.clone().handle(sized("l8s-b", CHAT)).await.unwrap();
        assert_eq!(gateway.waiting_shares.lock().len(), 1);
    }

    #[tokio::test]
    async fn an_answer_cut_by_an_error_is_not_whole() {
        let frames = stream::iter([Err::<Frame<Bytes>, BoxError>("connection reset".into())]);
        let (mut body, ends) = tracked(StreamBody::new(frames));
        assert!(matches!(body.frame().await, Some(Err(_))));
        drop(body);
        assert_eq!(*ends.lock().unwrap(), [false]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_messages_stream_gets_pings_while_its_engine_is_silent_between_events() {
        let start = "event: message_start\ndata: {\"type\":\"message_start\"}\n\n";
        let frames = stream::once(async move {
            tokio::time::sleep(Duration::from_millis(3500)).await;
            Ok::<_, Infallible>(Frame::data(Bytes::from(start)))
        })
        .chain(stream::iter([Ok(Frame::data(Bytes::from_static(
            b"event: content_block_delta\n",
        )))]))
        .chain(stream::once(async {
            tokio::time::sleep(Duration::from_millis(2500)).await;
            Ok(Frame::data(Bytes::from_static(
                b"data: {}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            )))
        }));
        let ends = Arc::new(StdMutex::new(Vec::new()));
        let seen = Arc::clone(&ends);
        let mut body = Tracked::new(
            StreamBody::new(Box::pin(frames)),
            Box::new(move |ended: Ended| seen.lock().unwrap().push(ended.whole)),
            IDLE,
            true,
            "Qwen3-0.6B".to_owned(),
        );
        let mut received = Vec::new();
        while let Some(frame) = body.frame().await {
            let data = frame.unwrap().into_data().unwrap();
            received.push(if data.as_ref() == PING {
                "ping"
            } else {
                "engine"
            });
        }
        assert_eq!(
            received,
            ["ping", "ping", "ping", "engine", "engine", "engine"],
            "pings while silent before the first event, and none inside one"
        );
        assert_eq!(*ends.lock().unwrap(), [true]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_messages_stream_of_carriage_returns_gets_pings_between_events_and_none_inside_one() {
        // A whole event ended by carriage returns alone, then silence; and an event whose last
        // carriage return and line feed come apart, with the silence between them.
        for (first, rest, pings) in [
            (
                "event: message_start\rdata: {}\r\r",
                "event: message_stop\rdata: {\"type\":\"message_stop\"}\r\r",
                2,
            ),
            (
                "event: message_start\ndata: {}\r",
                "\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                0,
            ),
        ] {
            let frames = stream::iter([Ok::<_, Infallible>(Frame::data(Bytes::from_static(
                first.as_bytes(),
            )))])
            .chain(stream::once(async move {
                tokio::time::sleep(Duration::from_millis(2500)).await;
                Ok(Frame::data(Bytes::from_static(rest.as_bytes())))
            }));
            let ends = Arc::new(StdMutex::new(Vec::new()));
            let seen = Arc::clone(&ends);
            let mut body = Tracked::new(
                StreamBody::new(Box::pin(frames)),
                Box::new(move |ended: Ended| seen.lock().unwrap().push(ended.whole)),
                IDLE,
                true,
                "Qwen3-0.6B".to_owned(),
            );
            let (mut pinged, mut engine) = (0, Vec::new());
            while let Some(frame) = body.frame().await {
                let data = frame.unwrap().into_data().unwrap();
                if data.as_ref() == PING {
                    pinged += 1;
                } else {
                    engine.extend_from_slice(&data);
                }
            }
            assert_eq!(pinged, pings, "{first:?}");
            assert_eq!(String::from_utf8(engine).unwrap(), format!("{first}{rest}"));
            assert_eq!(*ends.lock().unwrap(), [true], "{first:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_token_clock_starts_at_the_first_generated_output_on_every_api() {
        // Each API's events before any output, as if sent before prefill, then its first output.
        for (early, output) in [
            (
                "data: {\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":null}}]}\n\n",
                "data: {\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"The\"}}]}\n\ndata: [DONE]\n\n",
            ),
            (
                "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"output\":[]}}\n\nevent: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"message\",\"content\":[]}}\n\nevent: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"\"}\n\n",
                "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"The\"}\n\ndata: [DONE]\n\n",
            ),
            (
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"content\":[]}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"The\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            ),
        ] {
            let frames =
                stream::iter([early, ": ping\n\n"].map(|text| {
                    Ok::<_, Infallible>(Frame::data(Bytes::from_static(text.as_bytes())))
                }))
                .chain(stream::once(async move {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    Ok(Frame::data(Bytes::from_static(output.as_bytes())))
                }));
            let firsts = Arc::new(StdMutex::new(Vec::new()));
            let seen = Arc::clone(&firsts);
            let started = Instant::now();
            let mut body = Tracked::new(
                StreamBody::new(Box::pin(frames)),
                Box::new(move |ended: Ended| seen.lock().unwrap().push(ended.first_output)),
                IDLE,
                true,
                "Qwen3-0.6B".to_owned(),
            );
            let mut pings = 0;
            while let Some(frame) = body.frame().await {
                pings += usize::from(frame.unwrap().into_data().unwrap().as_ref() == PING);
            }
            assert_eq!(pings, 1, "{early}");
            assert_eq!(
                *firsts.lock().unwrap(),
                [Some(started + Duration::from_secs(2))],
                "{early}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_messages_stream_ends_as_not_whole_after_its_silence_bound_despite_pings() {
        let ends = Arc::new(StdMutex::new(Vec::new()));
        let seen = Arc::clone(&ends);
        let frames = stream::pending::<Result<Frame<Bytes>, Infallible>>();
        let mut body = Tracked::new(
            StreamBody::new(frames),
            Box::new(move |ended: Ended| seen.lock().unwrap().push(ended.whole)),
            Duration::from_secs(5),
            true,
            "Qwen3-0.6B".to_owned(),
        );
        let started = Instant::now();
        let mut pings = 0;
        while let Some(Ok(frame)) = body.frame().await {
            assert_eq!(frame.into_data().unwrap().as_ref(), PING);
            pings += 1;
        }
        assert_eq!(pings, 4);
        assert_eq!(started.elapsed(), Duration::from_secs(5));
        assert_eq!(*ends.lock().unwrap(), [false]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_engine_silent_for_the_idle_timeout_ends_its_answer_as_not_whole() {
        let first = Ok::<_, Infallible>(Frame::data(Bytes::from_static(b": ping\n\n")));
        let frames = stream::iter([first]).chain(stream::pending());
        let (mut body, ends) = tracked(StreamBody::new(frames));
        assert!(matches!(body.frame().await, Some(Ok(_))));
        let started = Instant::now();
        assert!(matches!(body.frame().await, Some(Err(_))));
        assert_eq!(started.elapsed(), IDLE);
        assert_eq!(*ends.lock().unwrap(), [false]);
    }

    fn passed<B>(inner: B, refuse: bool) -> (Passed<B>, Arc<StdMutex<Vec<bool>>>) {
        let ends = Arc::new(StdMutex::new(Vec::new()));
        let seen = Arc::clone(&ends);
        let settle: Settle = Box::new(move |whole| {
            seen.lock().unwrap().push(whole);
            if refuse {
                Err("refused".into())
            } else {
                Ok(())
            }
        });
        (Passed::new(inner, IDLE, None, Some(settle)), ends)
    }

    #[tokio::test(start_paused = true)]
    async fn a_passed_answer_is_bounded_by_its_silence_and_not_its_length() {
        let frames = stream::iter(0..3).then(|_| async {
            tokio::time::sleep(IDLE / 2).await;
            Ok::<_, Infallible>(Frame::data(Bytes::from_static(b"RIFF")))
        });
        let (body, ends) = passed(StreamBody::new(Box::pin(frames)), false);
        let started = Instant::now();
        assert_eq!(body.collect().await.unwrap().to_bytes(), "RIFFRIFFRIFF");
        assert!(started.elapsed() > IDLE);
        assert_eq!(*ends.lock().unwrap(), [true]);

        let first = Ok::<_, Infallible>(Frame::data(Bytes::from_static(b"RIFF")));
        let frames = stream::iter([first]).chain(stream::pending());
        let (mut body, ends) = passed(StreamBody::new(frames), false);
        assert!(matches!(body.frame().await, Some(Ok(_))));
        let started = Instant::now();
        assert!(matches!(body.frame().await, Some(Err(_))));
        assert_eq!(started.elapsed(), IDLE);
        assert_eq!(*ends.lock().unwrap(), [false]);
    }

    #[tokio::test]
    async fn a_passed_answer_refused_at_its_end_ends_with_an_error_in_place_of_its_last_frame() {
        let (mut body, ends) = passed(Full::new(Bytes::from_static(b"RIFF")), true);
        assert!(matches!(body.frame().await, Some(Err(_))));
        assert_eq!(*ends.lock().unwrap(), [true]);
        let frames = stream::iter([Ok::<_, Infallible>(Frame::data(Bytes::from_static(
            b"RIFF",
        )))]);
        let (mut body, ends) = passed(StreamBody::new(frames), true);
        assert!(matches!(body.frame().await, Some(Ok(_))));
        assert!(matches!(body.frame().await, Some(Err(_))));
        assert_eq!(*ends.lock().unwrap(), [true]);
        let (body, ends) = passed(Empty::<Bytes>::new(), false);
        drop(body);
        assert_eq!(*ends.lock().unwrap(), [false], "a client gone first");
    }
}
