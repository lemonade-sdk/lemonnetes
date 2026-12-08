//! Lemonnetes's code runner: an MCP server with one tool, `run`, which runs Python or shell in a
//! sandbox of its own, claimed from agent-sandbox for that one call and deleted after it.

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

mod sandbox;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use policy::CallerKind;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tracing::Level;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::sandbox::{Language, MAX_OUTPUT, Sandboxes};

const LISTEN: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8080);
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest program a call takes.
const MAX_CODE: u64 = 256 << 10;
const ACCEPT_RETRY: Duration = Duration::from_millis(100);
/// How long calls get, once Kubernetes asks the runner to stop, to delete their sandboxes and
/// answer, within the pod's 30 s grace period.
const DRAIN: Duration = Duration::from_secs(25);

#[derive(Clone)]
struct Runner {
    sandboxes: Arc<Sandboxes>,
    /// Runs at once; a call past them is told to try again.
    runs: Arc<Semaphore>,
    limit: Duration,
}

impl Runner {
    fn tool(&self) -> Tool {
        let schema = json!({
            "type": "object",
            "properties": {
                "language": {"type": "string", "enum": ["python", "shell"]},
                "code": {"type": "string", "maxLength": MAX_CODE},
            },
            "required": ["language", "code"],
            "additionalProperties": false,
        });
        Tool::new(
            "run",
            format!(
                "Runs a Python 3 program (language python) or a POSIX shell script (language shell) in a new sandbox with no network, no credentials, and no files from earlier calls, and returns its exit code, stdout, and stderr, each cut to its first {} KiB. It runs for at most {} s. It can't read the caller's files, so send what the program needs in its code. Python has its standard library and only what else the sandbox's image holds; with no network, nothing more can be installed.",
                MAX_OUTPUT >> 10,
                self.limit.as_secs()
            ),
            schema.as_object().cloned().unwrap_or_default(),
        )
    }
}

/// A result the model reads as a failure, saying why.
fn failed(why: &str) -> CallToolResult {
    CallToolResult::structured_error(json!({"error": why}))
}

impl ServerHandler for Runner {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + Send + '_ {
        std::future::ready(Ok(ListToolsResult::with_all_items(vec![self.tool()])))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name != "run" {
            return Err(ErrorData::invalid_params("the only tool is run", None));
        }
        let Some(caller) = caller_of(context.extensions.get::<http::request::Parts>()) else {
            return Ok(failed("the call came without its caller's kind from the gateway").into());
        };
        let arguments = request.arguments.unwrap_or_default();
        let language = arguments
            .get("language")
            .and_then(Value::as_str)
            .and_then(Language::parse);
        let code = arguments
            .get("code")
            .and_then(Value::as_str)
            .filter(|c| c.len() as u64 <= MAX_CODE);
        let (Some(language), Some(code)) = (language, code) else {
            return Ok(failed(&format!(
                "send language, python or shell, and code, at most {} KiB",
                MAX_CODE >> 10
            ))
            .into());
        };
        let Ok(_run) = self.runs.clone().try_acquire_owned() else {
            return Ok(failed("the code runner is busy; try again shortly").into());
        };
        let result = match self
            .sandboxes
            .run(language, code, caller, &context.ct)
            .await
        {
            Ok(ran) => {
                tracing::info!(
                    started_in_ms = ran.started_in.as_millis(),
                    exit_code = ran.exit_code,
                    caller_kind = caller.as_str(),
                    "ran a program"
                );
                let text = |o: &sandbox::Output| String::from_utf8_lossy(&o.kept).into_owned();
                let result = json!({
                    "exitCode": ran.exit_code,
                    "timedOut": ran.timed_out,
                    "stdout": text(&ran.stdout),
                    "stderr": text(&ran.stderr),
                    "stdoutBytes": ran.stdout.total,
                    "stderrBytes": ran.stderr.total,
                });
                if ran.timed_out {
                    CallToolResult::structured_error(result)
                } else {
                    CallToolResult::structured(result)
                }
            }
            Err(sandbox::Failed(why)) => {
                tracing::warn!(why, "a program didn't run");
                failed(&why)
            }
        };
        Ok(result.into())
    }
}

/// The caller's kind the gateway set on the request, never its client; none if it's missing, as
/// on a request that didn't come through the gateway and agentgateway.
fn caller_of(request: Option<&http::request::Parts>) -> Option<CallerKind> {
    let value = request?.headers.get(CallerKind::HEADER)?;
    Some(
        value
            .to_str()
            .map_or(CallerKind::Unknown, CallerKind::parse),
    )
}

fn setting(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("{name} is unset"))
}

async fn run() -> Result<(), String> {
    let namespace = setting("L8S_SANDBOX_NAMESPACE")?;
    let pool = setting("L8S_SANDBOX_POOL")?;
    let hosts = setting("L8S_RUNNER_HOSTS")?;
    let limit: u64 = setting("L8S_RUN_SECONDS")?
        .parse()
        .map_err(|e| format!("L8S_RUN_SECONDS: {e}"))?;
    if limit > sandbox::MAX_RUN.as_secs() {
        return Err(format!(
            "L8S_RUN_SECONDS is at most {}, so a call ends before the gateway stops waiting",
            sandbox::MAX_RUN.as_secs()
        ));
    }
    let runs: usize = setting("L8S_RUNS")?
        .parse()
        .map_err(|e| format!("L8S_RUNS: {e}"))?;
    let cluster_dns: IpAddr = setting("L8S_CLUSTER_DNS")?
        .parse()
        .map_err(|e| format!("L8S_CLUSTER_DNS: {e}"))?;
    let client = kube::Client::try_default()
        .await
        .map_err(|e| e.to_string())?;
    let limit = Duration::from_secs(limit);
    let stopping = CancellationToken::new();
    let sandboxes = Sandboxes::new(
        client,
        &namespace,
        pool,
        limit,
        cluster_dns,
        stopping.clone(),
    );
    let runner = Runner {
        sandboxes: Arc::new(sandboxes),
        runs: Arc::new(Semaphore::new(runs)),
        limit,
    };
    // Stateless, answered in JSON: each call stands alone, as each sandbox does.
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_allowed_hosts(hosts.split(',').map(str::to_owned));
    let service = TowerToHyperService::new(StreamableHttpService::new(
        move || Ok(runner.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    ));
    let listener = TcpListener::bind(LISTEN)
        .await
        .map_err(|e| format!("{LISTEN}: {e}"))?;
    tracing::info!(listen = %LISTEN, "serving");
    let mut terminate = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
    let graceful = GracefulShutdown::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else {
                    tokio::time::sleep(ACCEPT_RETRY).await;
                    continue;
                };
                let service = service.clone();
                let watcher = graceful.watcher();
                tokio::spawn(async move {
                    let connection = http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(HEADER_TIMEOUT)
                        .serve_connection(TokioIo::new(stream), service);
                    if let Err(error) = watcher.watch(connection).await {
                        tracing::debug!(%error, "a connection ended with an error");
                    }
                });
            }
            _ = terminate.recv() => break,
        }
    }
    drop(listener);
    stopping.cancel();
    if tokio::time::timeout(DRAIN, graceful.shutdown())
        .await
        .is_err()
    {
        tracing::warn!("stopped with calls still answering");
    }
    Ok(())
}

fn main() -> ExitCode {
    // The runner's own lines at info; rmcp's at info repeat each request's client details.
    tracing_subscriber::fmt()
        .json()
        .with_current_span(false)
        .with_span_list(false)
        .finish()
        .with(
            Targets::new()
                .with_target(env!("CARGO_CRATE_NAME"), Level::INFO)
                .with_default(Level::WARN),
        )
        .init();
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "no runtime");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error, "stopped");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_needs_the_callers_kind_from_the_gateway() {
        let with = |value: Option<&str>| {
            let mut request = http::Request::post("/mcp");
            if let Some(value) = value {
                request = request.header(CallerKind::HEADER, value);
            }
            request.body(()).unwrap().into_parts().0
        };

        assert_eq!(caller_of(None), None);
        assert_eq!(caller_of(Some(&with(None))), None);
        assert_eq!(
            caller_of(Some(&with(Some("agent-unattended")))),
            Some(CallerKind::AgentUnattended)
        );
        assert_eq!(
            caller_of(Some(&with(Some("someone")))),
            Some(CallerKind::Unknown)
        );
    }
}
