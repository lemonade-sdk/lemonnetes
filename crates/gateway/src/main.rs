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

mod fields;
mod label;
mod metrics;
mod refusal;
mod server;
mod sources;
mod tls;

use std::convert::Infallible;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use control::Control;
use http::{Request, Response};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::{GracefulShutdown, Watcher};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;
use tracing_appender::non_blocking::{NonBlockingBuilder, WorkerGuard};

use crate::server::{Gateway, HEADERS_TIMEOUT, HOLD, SLOT_WAIT};
use crate::sources::Sources;

const LISTEN: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED), 13308);
/// Kubelet's liveness probe, in plain HTTP, apart from the TLS port's connections.
const HEALTH: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED), 13309);
/// Prometheus's scrapes, in plain HTTP, which the chart admits only from Prometheus's pods.
const METRICS: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED), 13310);
/// Connections each plain HTTP port serves at once.
const PLAIN_CONNECTIONS: usize = 4;
const CERTIFICATE: &str = "/etc/l8s/tls/tls.crt";
const KEY: &str = "/etc/l8s/tls/tls.key";
const MAX_CONNECTIONS: usize = 512;
/// Connections one address may hold, before any key is checked, unless the chart sets another.
const CONNECTIONS_PER_SOURCE: usize = 64;
/// Requests each engine works on at once, unless the chart sets another: Lemonade's llama-server
/// has as many slots.
const ENGINE_PARALLEL: usize = 4;
/// Bytes of request bodies held at once, well under the gateway's memory limit: each counts
/// twice, as read and as sent on, and is never parsed into more.
const BODY_BUDGET: u32 = 128 << 20;
/// Lemonade sends `: ping` every second while a chat completions or Responses stream is open,
/// prefill included, so a minute of silence means it's gone.
const IDLE_TIMEOUT_SECONDS: u64 = 60;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// A client gets this long to send a request's headers, so an idle connection doesn't hold a slot.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// How long answers in flight get to finish after Kubernetes asks the gateway to stop, unless the
/// chart sets another: as long as an answer that isn't streamed may take.
const DRAIN_SECONDS: u64 = 600;
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

fn main() -> ExitCode {
    // Lossless: a stalled log pipe makes writers wait once the buffer is full, but drops no audit
    // line; until then, workers never block on it while control holds its lock.
    let (writer, flush) = NonBlockingBuilder::default()
        .lossy(false)
        .finish(std::io::stdout());
    tracing_subscriber::fmt()
        .json()
        .with_current_span(false)
        .with_writer(writer)
        .init();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "the gateway couldn't start");
            return ExitCode::FAILURE;
        }
    };
    run_to_end(runtime, flush, async {
        match run().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                tracing::error!(%error, "the gateway stopped");
                ExitCode::FAILURE
            }
        }
    })
}

/// Runs `work`, then stops `runtime` before `flush`: requests still open in its tasks write their
/// end to the log as those tasks drop.
fn run_to_end<T>(runtime: Runtime, flush: WorkerGuard, work: impl Future<Output = T>) -> T {
    let ended = runtime.block_on(work);
    drop(runtime);
    drop(flush);
    ended
}

/// A setting the chart passes in the environment, or `default` without one or with an empty one, as
/// a chart renders a value missing from an upgrade's `--reuse-values`.
fn setting<T>(name: &str, default: Option<T>) -> Result<T, String>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    match std::env::var(name) {
        Ok(text) if !text.is_empty() => text.parse().map_err(|e| format!("{name}: {e}")),
        _ => default.ok_or_else(|| format!("{name} is unset")),
    }
}

/// What the chart passes the gateway in its environment.
struct Settings {
    lemonade_key: String,
    max_session: Duration,
    idle: Duration,
    per_source: usize,
    engine_parallel: usize,
    headers: Duration,
    slot_wait: Duration,
    hold: Duration,
    drain: Duration,
}

impl Settings {
    fn from_env() -> Result<Self, String> {
        let seconds = |name, default: u64| setting(name, Some(default)).map(Duration::from_secs);
        let max_days: u64 = setting("L8S_MAX_SESSION_DAYS", None)?;
        Ok(Self {
            lemonade_key: setting("LEMONADE_API_KEY", None)?,
            max_session: Duration::from_secs(max_days.saturating_mul(86_400)),
            idle: seconds("L8S_IDLE_TIMEOUT_SECONDS", IDLE_TIMEOUT_SECONDS)?,
            per_source: setting("L8S_CONNECTIONS_PER_SOURCE", Some(CONNECTIONS_PER_SOURCE))?,
            engine_parallel: setting("L8S_ENGINE_PARALLEL", Some(ENGINE_PARALLEL))?,
            headers: seconds("L8S_HEADERS_TIMEOUT_SECONDS", HEADERS_TIMEOUT.as_secs())?,
            slot_wait: seconds("L8S_SLOT_WAIT_SECONDS", SLOT_WAIT.as_secs())?,
            hold: seconds("L8S_HOLD_SECONDS", HOLD.as_secs())?,
            drain: seconds("L8S_DRAIN_SECONDS", DRAIN_SECONDS)?,
        })
    }
}

async fn run() -> Result<(), String> {
    let settings = Settings::from_env()?;
    let certificate = tls::Reloading::new(PathBuf::from(CERTIFICATE), PathBuf::from(KEY))?;
    let acceptor = TlsAcceptor::from(certificate.server_config().map_err(|e| e.to_string())?);
    let kube_config = kube::Config::infer().await.map_err(|e| e.to_string())?;
    let namespace = kube_config.default_namespace.clone();
    let (control, mut control_tasks) = Control::start(
        kube_config,
        &namespace,
        settings.max_session,
        std::env::var("L8S_TOOLS_CONFIGMAP").ok(),
    )
    .map_err(|e| e.to_string())?;
    let gateway = Arc::new(
        Gateway::new(
            control,
            settings.lemonade_key,
            BODY_BUDGET,
            settings.idle,
            settings.engine_parallel,
        )
        .with_waits(settings.headers, settings.slot_wait)
        .with_hold(settings.hold)
        .with_tools(std::env::var("L8S_AGENTGATEWAY_URL").ok()),
    );
    tokio::spawn(certificate.clone().watch());
    tokio::spawn(gateway.clone().preload());
    let listener = TcpListener::bind(LISTEN)
        .await
        .map_err(|e| format!("{LISTEN}: {e}"))?;
    let health = TcpListener::bind(HEALTH)
        .await
        .map_err(|e| format!("{HEALTH}: {e}"))?;
    let metrics = TcpListener::bind(METRICS)
        .await
        .map_err(|e| format!("{METRICS}: {e}"))?;
    tokio::spawn(serve_plain(health, |request| {
        std::future::ready(server::live(&request))
    }));
    let scraped = gateway.clone();
    tokio::spawn(serve_plain(metrics, move |request| {
        let scraped = scraped.clone();
        let expires = certificate.expires();
        async move { scraped.metrics(&request, expires).await }
    }));
    tracing::info!(listen = %LISTEN, health = %HEALTH, metrics = %METRICS, "serving");
    let mut terminate = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
    let graceful = GracefulShutdown::new();
    let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let sources = Sources::new(settings.per_source);
    loop {
        let accepted = async {
            let permit = connections.clone().acquire_owned().await;
            (permit, listener.accept().await)
        };
        tokio::select! {
            (permit, accepted) = accepted => {
                let (Ok(permit), Ok((stream, peer))) = (permit, accepted) else {
                    tokio::time::sleep(ACCEPT_RETRY).await;
                    continue;
                };
                let Some(admitted) = sources.admit(peer.ip()) else {
                    tracing::debug!(source = %peer.ip(), "closed a connection past its source's share");
                    continue;
                };
                if let Err(error) = stream.set_nodelay(true) {
                    tracing::debug!(%error, "kept Nagle's algorithm on a connection");
                }
                let acceptor = acceptor.clone();
                let gateway = gateway.clone();
                let watcher = graceful.watcher();
                tokio::spawn(async move {
                    let _held = (permit, admitted);
                    serve_tls(stream, &acceptor, gateway, watcher).await;
                });
            }
            ended = control_tasks.join_next() => {
                return Err(format!("a watch of control's stopped ({ended:?}), so the gateway exits to be restarted"));
            }
            _ = terminate.recv() => break,
        }
    }
    drop(listener);
    if tokio::time::timeout(settings.drain, graceful.shutdown())
        .await
        .is_err()
    {
        tracing::warn!("stopped with answers still streaming");
    }
    Ok(())
}

/// Serves one front-door connection over TLS until it ends, or until `watcher` says to stop.
async fn serve_tls(
    stream: TcpStream,
    acceptor: &TlsAcceptor,
    gateway: Arc<Gateway>,
    watcher: Watcher,
) {
    let Ok(Ok(tls)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await else {
        return;
    };
    let service = service_fn(move |request| gateway.clone().handle(request));
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .serve_connection(TokioIo::new(tls), service);
    if let Err(error) = watcher.watch(connection).await {
        tracing::debug!(%error, "a connection ended with an error");
    }
}

/// Answers plain HTTP on `listener` with `respond`, with connections of its own: a TLS port whose
/// every connection is taken stays live and scraped, and a stuck runtime doesn't.
async fn serve_plain<F, A>(listener: TcpListener, respond: F)
where
    F: Fn(Request<Incoming>) -> A + Clone + Send + Sync + 'static,
    A: Future<Output = Response<server::Body>> + Send + 'static,
{
    let connections = Arc::new(Semaphore::new(PLAIN_CONNECTIONS));
    loop {
        let Ok(permit) = connections.clone().acquire_owned().await else {
            return;
        };
        let Ok((stream, _)) = listener.accept().await else {
            tokio::time::sleep(ACCEPT_RETRY).await;
            continue;
        };
        let respond = respond.clone();
        tokio::spawn(async move {
            let _held = permit;
            let service = service_fn(move |request| {
                let response = respond(request);
                async move { Ok::<_, Infallible>(response.await) }
            });
            let connection = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(HEADER_TIMEOUT)
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), service);
            if let Err(error) = connection.await {
                tracing::debug!(%error, "a plain HTTP connection ended with an error");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;

    #[tokio::test]
    async fn the_health_port_answers_the_liveness_probe_however_many_probes_came_before() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(serve_plain(listener, |request| {
            std::future::ready(server::live(&request))
        }));
        for _ in 0..PLAIN_CONNECTIONS * 2 {
            let mut probe = TcpStream::connect(address).await.unwrap();
            probe
                .write_all(b"GET /livez HTTP/1.1\r\nhost: gateway\r\n\r\n")
                .await
                .unwrap();
            let mut answer = String::new();
            tokio::time::timeout(Duration::from_secs(5), probe.read_to_string(&mut answer))
                .await
                .unwrap()
                .unwrap();
            assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
            assert!(answer.ends_with("\r\n\r\nok"), "{answer}");
        }
    }
}
