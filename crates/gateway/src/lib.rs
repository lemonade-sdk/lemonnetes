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
pub mod jobs;
pub mod label;
pub mod metrics;
pub mod refusal;
pub mod server;
pub mod sources;
pub mod tls;

use std::future::Future;

use tokio::runtime::Runtime;
use tracing_appender::non_blocking::WorkerGuard;

/// Runs `work`, then stops `runtime` before `flush`: requests still open in its tasks write their
/// end to the log as those tasks drop.
pub fn run_to_end<T>(runtime: Runtime, flush: WorkerGuard, work: impl Future<Output = T>) -> T {
    let ended = runtime.block_on(work);
    drop(runtime);
    drop(flush);
    ended
}
