//! Lemonnetes's gateway: HTTPS on one port, a key per person checked by control in this process,
//! and each request sent only to the engine that serves exactly its session's label.

#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::dbg_macro,
        clippy::indexing_slicing
    )
)]

mod admit;
mod budget;
pub mod fields;
mod forward;
#[cfg(test)]
mod harness;
pub mod jobs;
pub mod mcp;
mod metrics;
mod preload;
mod refusal;
mod relay;
pub mod routes;
pub mod stream;
pub mod transport;

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use control::Control;
use http_body_util::combinators::BoxBody;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use parking_lot::Mutex;
use tokio::runtime::Runtime;
use tokio::sync::Semaphore;
use tracing_appender::non_blocking::WorkerGuard;

use crate::admit::{Admission, Sticky, Waits};
use crate::budget::UserShare;
use crate::metrics::Metrics;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Body = BoxBody<Bytes, BoxError>;

/// The largest JSON answer, or line of a streamed one, read whole, to give back its `model` as the
/// client named it.
const MAX_ANSWER: usize = 8 << 20;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long an answer that isn't streamed may take to load, prefill, and generate, as the chart's
/// default: Lemonade sends its headers only once it's done.
const HEADERS_TIMEOUT: Duration = Duration::from_secs(600);

/// How long an admitted request waits for one of its engine's slots, as the chart's default: long
/// enough for a model's load and a long answer ahead of it.
const SLOT_WAIT: Duration = Duration::from_secs(300);

/// How long a request waits for its engine to become ready, as the chart's default: through the
/// kubelet's delivery of a changed engine list, up to its 60 s sync, its pins, and a load.
const HOLD: Duration = Duration::from_secs(120);

pub struct Gateway {
    control: Control,
    lemonade_key: String,
    /// Bytes of request bodies held at once, from before one is read until it's sent on: each
    /// takes twice its declared length, or `MAX_BODY`, while it's read and checked, then the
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
    /// Requests each engine works on at once: its llama-server's slots, which the chart sets.
    engine_parallel: usize,
    client: Client<HttpConnector, BoxBody<Bytes, Infallible>>,
    engines: Mutex<HashMap<String, Admission>>,
    waits: Mutex<HashMap<String, Waits>>,
    /// Each session's last engine, so its prompt cache stays warm.
    sticky: Mutex<Sticky>,
    /// By engine, the endpoint it was asked to load at, so a failed load isn't asked again until
    /// its Lemonade is replaced: Lemonade unloads every engine to retry a failed load.
    load_asked: Mutex<HashMap<String, String>>,
    metrics: Arc<Metrics>,
    /// agentgateway, if this install serves tools.
    tools: Option<mcp::Tools>,
}

impl Gateway {
    pub fn new(
        control: Control,
        lemonade_key: String,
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
            load_asked: Mutex::default(),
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
}

/// Runs `work`, then stops `runtime` before `flush`: requests still open in its tasks write their
/// end to the log as those tasks drop.
pub fn run_to_end<T>(runtime: Runtime, flush: WorkerGuard, work: impl Future<Output = T>) -> T {
    let ended = runtime.block_on(work);
    drop(runtime);
    drop(flush);
    ended
}
