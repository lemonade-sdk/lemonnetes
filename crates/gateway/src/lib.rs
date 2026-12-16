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

pub mod fields;
pub mod label;
pub mod metrics;
pub mod progress;
pub mod refusal;
pub mod server;
pub mod sources;
pub mod tls;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::Watcher;
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio_rustls::TlsAcceptor;
use tracing_appender::non_blocking::WorkerGuard;

use crate::progress::WriteProgress;
use crate::server::Gateway;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// A client gets this long to send a request's headers, so an idle connection doesn't hold a slot.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(10);

/// Runs `work`, then stops `runtime` before `flush`: requests still open in its tasks write their
/// end to the log as those tasks drop.
pub fn run_to_end<T>(runtime: Runtime, flush: WorkerGuard, work: impl Future<Output = T>) -> T {
    let ended = runtime.block_on(work);
    drop(runtime);
    drop(flush);
    ended
}

/// Serves one front-door connection over TLS until it ends, its client reads nothing for `idle`
/// while an answer waits to go out, or `watcher` says to stop.
pub async fn serve_tls(
    stream: TcpStream,
    idle: Duration,
    acceptor: &TlsAcceptor,
    gateway: Arc<Gateway>,
    watcher: Watcher,
) {
    let stream = WriteProgress::new(stream, idle);
    let Ok(Ok(tls)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await else {
        return;
    };
    let service = service_fn(move |request| gateway.clone().handle(request));
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .serve_connection(TokioIo::new(tls), service);
    match watcher.watch(connection).await {
        Err(error) if error.is_parse() => tracing::warn!(
            %error,
            "a client sent a request that isn't HTTP the gateway can read: it was answered with an error status and no body, and its connection closed"
        ),
        Err(error) => tracing::debug!(%error, "a connection ended with an error"),
        Ok(()) => {}
    }
}
