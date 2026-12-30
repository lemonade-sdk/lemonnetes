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
pub mod preload;
mod queue;
mod refusal;
pub mod relay;
pub mod routes;
pub mod sandbox_key;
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
use tracing::Level;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::SubscriberExt;

use crate::admit::{CLASS_AGING, ENGINE_WAITING, KEPT_SLOTS, Sticky, Waits};
use crate::budget::UserShare;
use crate::metrics::Metrics;
use crate::queue::{Limits, Queue};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Body = BoxBody<Bytes, BoxError>;

/// The largest JSON answer, or line of a streamed one, read whole, to give back its `model` as the
/// client named it.
const MAX_ANSWER: usize = 8 << 20;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Config {
    pub lemonade_key: String,
    /// Bytes of request bodies held at once: each counts twice while it's read and checked, then
    /// as sent on, and is never parsed into more.
    pub body_budget: u32,
    /// How long a streamed answer may be silent before it ends as not whole.
    pub idle_timeout: Duration,
    /// How long an answer that isn't streamed gets until its headers, and a Messages API stream
    /// gets of silence: Lemonade's converter drops its own heartbeats there, so a prefill sends
    /// nothing at all.
    pub headers_timeout: Duration,
    pub slot_wait: Duration,
    /// How long a request whose model has engines at its label, none ready, waits for one.
    pub hold: Duration,
    /// Requests each engine works on at once: its llama-server's slots.
    pub engine_parallel: usize,
    /// agentgateway's URL, if this install serves tools.
    pub tools: Option<String>,
}

pub struct Gateway {
    control: Control,
    config: Config,
    /// Each body takes twice its declared length, or `MAX_BODY`, while it's read and checked.
    body_budget: Arc<Semaphore>,
    /// By `User` UID.
    user_shares: Mutex<HashMap<String, UserShare>>,
    /// By label.
    waiting_shares: Mutex<HashMap<String, Arc<Semaphore>>>,
    client: Client<HttpConnector, BoxBody<Bytes, Infallible>>,
    queue: Queue,
    waits: Mutex<HashMap<String, Waits>>,
    /// Each session's last engine, so its prompt cache stays warm.
    sticky: Mutex<Sticky>,
    /// By engine, the endpoint it was asked to load at, so a failed load isn't asked again until
    /// its Lemonade is replaced: Lemonade unloads every engine to retry a failed load.
    load_asked: Mutex<HashMap<String, String>>,
    metrics: Arc<Metrics>,
    tools: Option<mcp::Tools>,
    sandbox_keys: Option<sandbox_key::SandboxKeys>,
}

impl Gateway {
    pub fn new(control: Control, config: Config) -> Self {
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(CONNECT_TIMEOUT));
        connector.set_nodelay(true);
        Self {
            control,
            body_budget: Arc::new(Semaphore::new(config.body_budget as usize)),
            user_shares: Mutex::default(),
            waiting_shares: Mutex::default(),
            // Lemonade closes a connection after a streamed answer though it says keep-alive, so a
            // reused one can fail a request already sent.
            client: Client::builder(TokioExecutor::new())
                .pool_max_idle_per_host(0)
                .build(connector),
            queue: Queue::new(Limits {
                slots: config.engine_parallel,
                kept: KEPT_SLOTS,
                waiting: ENGINE_WAITING,
                aging: CLASS_AGING,
            }),
            waits: Mutex::default(),
            sticky: Mutex::default(),
            load_asked: Mutex::default(),
            metrics: Arc::default(),
            tools: config.tools.clone().map(mcp::Tools::new),
            sandbox_keys: None,
            config,
        }
    }

    /// The gateway, also trading warm agent sandboxes' tokens for keys at `POST /sandbox/key`.
    #[must_use]
    pub fn with_sandbox_keys(mut self, keys: sandbox_key::SandboxKeys) -> Self {
        self.sandbox_keys = Some(keys);
        self
    }
}

/// The gateway's log, as JSON lines to `writer`. kube's own lines below ERROR are left out: they
/// quote what the API server sent, as a list that didn't parse, its Users and Sessions included.
pub fn log<W>(writer: W) -> impl tracing::Subscriber + Send + Sync + 'static
where
    W: for<'w> tracing_subscriber::fmt::MakeWriter<'w> + Send + Sync + 'static,
{
    let kube = Targets::new()
        .with_default(Level::INFO)
        .with_target("kube_client", Level::ERROR)
        .with_target("kube_runtime", Level::ERROR);
    tracing_subscriber::fmt()
        .json()
        .with_current_span(false)
        .with_writer(writer)
        .finish()
        .with(kube)
}

/// Runs `work`, then stops `runtime` before `flush`: requests still open in its tasks write their
/// end to the log as those tasks drop.
pub fn run_to_end<T>(runtime: Runtime, flush: WorkerGuard, work: impl Future<Output = T>) -> T {
    let ended = runtime.block_on(work);
    drop(runtime);
    drop(flush);
    ended
}
