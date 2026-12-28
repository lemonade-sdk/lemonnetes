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
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tracing::Level;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::sandbox::{Language, Sandboxes};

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
        // agentgateway lists it with the Tool's own description and input schema.
        let run = Tool::new_with_raw(
            "run",
            None,
            Map::from_iter([("type".to_owned(), json!("object"))]),
        );
        std::future::ready(Ok(ListToolsResult::with_all_items(vec![run])))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name != "run" {
            return Err(ErrorData::invalid_params("the only tool is run", None));
        }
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
        let result = match self.sandboxes.run(language, code, &context.ct).await {
            Ok(ran) => {
                tracing::info!(
                    started_in_ms = ran.started_in.as_millis(),
                    exit_code = ran.exit_code,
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
                    _ = watcher.watch(connection).await;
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

/// The runner's log, as JSON lines to `writer`: its own lines at info; rmcp's at info repeat each
/// request's client details, and kube's below error quote what the API server sent.
fn log<W>(writer: W) -> impl tracing::Subscriber + Send + Sync + 'static
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    tracing_subscriber::fmt()
        .json()
        .with_current_span(false)
        .with_span_list(false)
        .with_writer(writer)
        .finish()
        .with(
            Targets::new()
                .with_target(env!("CARGO_CRATE_NAME"), Level::INFO)
                .with_target("kube_client", Level::ERROR)
                .with_target("kube_runtime", Level::ERROR)
                .with_default(Level::WARN),
        )
}

fn main() -> ExitCode {
    log(std::io::stdout).init();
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
    use std::io;
    use std::sync::{Arc, Mutex};

    use kube::api::{ApiResource, DynamicObject, ListParams};
    use kube::core::GroupVersionKind;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl MakeWriter<'_> for Captured {
        type Writer = Self;

        fn make_writer(&self) -> Self {
            self.clone()
        }
    }

    #[tokio::test]
    async fn a_list_that_doesnt_parse_stays_out_of_the_log() {
        let canary = format!("keyhash-{}", std::process::id());
        let list = format!(
            r#"{{"kind":"List","metadata":{{}},"items":[{{"metadata":{{"name":"{canary}"}}}}],"items":7}}"#
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut read = Vec::new();
            while !read.ends_with(b"\r\n\r\n") {
                let mut byte = [0u8; 1];
                if socket.read(&mut byte).await.unwrap() == 0 {
                    break;
                }
                read.push(byte[0]);
            }
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{list}",
                list.len()
            );
            socket.write_all(answer.as_bytes()).await.unwrap();
        });
        let logged = Captured::default();
        let _logging = tracing::subscriber::set_default(super::log(logged.clone()));
        let client = kube::Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap();
        let resource = ApiResource::from_gvk(&GroupVersionKind::gvk("", "v1", "ConfigMap"));
        let configs = kube::Api::<DynamicObject>::namespaced_with(client, "lemonade", &resource);
        assert!(configs.list(&ListParams::default()).await.is_err());
        let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
        assert!(!text.contains(&canary), "{text}");
    }
}
