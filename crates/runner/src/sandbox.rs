//! One sandbox per call: claimed from agent-sandbox's warm pool, which hands each claim a pod no
//! call has used; run once through the API server's exec; deleted.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Status;
use kube::api::{ApiResource, AttachParams, DeleteParams, DynamicObject, PostParams};
use kube::core::GroupVersionKind;
use kube::runtime::wait::await_condition;
use kube::{Api, Client, ResourceExt};
use policy::CallerKind;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// How long a sandbox may take to start.
const START_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest a program may run: with its sandbox's start and a margin for the claim and the
/// answer, a call ends before the gateway and agentgateway stop waiting for it.
pub const MAX_RUN: Duration = Duration::from_secs(480);
const _: () = assert!(
    START_TIMEOUT.as_secs() + MAX_RUN.as_secs() + 60 <= policy::TOOL_ANSWER_TIMEOUT.as_secs()
);
/// How long past its run a claim lives if the runner stops before deleting it: agent-sandbox
/// deletes it then.
const CLAIM_MARGIN: Duration = Duration::from_secs(60);
/// How long one call to the API server may take: kube's client sets no read timeout of its own,
/// so a stalled call would hold a run's place.
const API_TIMEOUT: Duration = Duration::from_secs(10);
/// Tries at deleting a claim, a second apart, before its shutdown time is left to delete it.
const DELETE_ATTEMPTS: u32 = 3;
const DELETE_RETRY: Duration = Duration::from_secs(1);
/// The bytes kept of each of stdout and stderr; the rest is read and counted.
pub const MAX_OUTPUT: usize = 64 << 10;
/// The annotation of a Sandbox whose pod came from a warm pool, naming the pod.
const POD_NAME: &str = "agents.x-k8s.io/pod-name";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Python,
    Shell,
}

impl Language {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "python" => Some(Self::Python),
            "shell" => Some(Self::Shell),
            _ => None,
        }
    }

    /// The command that runs a program read from stdin. It saves the whole program first: an exec
    /// whose process exits with more stdin unread than the node buffers never sends its status.
    /// Python writes as it goes, as a terminal shows it, so a run out of time returns what it
    /// printed.
    fn command(self) -> &'static [&'static str] {
        match self {
            Self::Python => &[
                "sh",
                "-c",
                "cat > /tmp/program.py && exec python3 -u /tmp/program.py",
            ],
            Self::Shell => &[
                "sh",
                "-c",
                "cat > /tmp/program.sh && exec sh /tmp/program.sh",
            ],
        }
    }
}

/// One stream's output: its first `MAX_OUTPUT` bytes, and how many there were.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Output {
    pub kept: Vec<u8>,
    pub total: usize,
}

impl Output {
    /// Reads `from` to its end into this, so what came stays here if the read stops early.
    async fn read(&mut self, mut from: impl AsyncRead + Unpin) -> std::io::Result<()> {
        let mut chunk = vec![0u8; 8192];
        loop {
            let n = from.read(&mut chunk).await?;
            if n == 0 {
                return Ok(());
            }
            let room = MAX_OUTPUT.saturating_sub(self.kept.len()).min(n);
            self.kept
                .extend_from_slice(chunk.get(..room).unwrap_or_default());
            self.total = self.total.saturating_add(n);
        }
    }
}

/// What one run did.
#[derive(Debug)]
pub struct Ran {
    /// The program's exit code, if it exited with one.
    pub exit_code: Option<i32>,
    /// It ran out of time, and its output is what it wrote until then.
    pub timed_out: bool,
    pub stdout: Output,
    pub stderr: Output,
    /// From the claim until the sandbox's pod was ready.
    pub started_in: Duration,
}

/// Why a call ran nothing, said without the program or its output.
#[derive(Debug)]
pub struct Failed(pub String);

pub struct Sandboxes {
    claims: Api<DynamicObject>,
    backing: Api<DynamicObject>,
    pods: Api<Pod>,
    pool: String,
    limit: Duration,
    /// Cluster DNS, which a sandbox is ready only once it can't reach: it must answer here, or a
    /// sandbox failing to reach it shows nothing.
    cluster_dns: SocketAddr,
    /// Cancelled when the runner stops, ending every run.
    stopping: CancellationToken,
}

/// The exit code a finished exec's status reports.
fn exit_code(status: &Status) -> Option<i32> {
    if status.status.as_deref() == Some("Success") {
        return Some(0);
    }
    status
        .details
        .as_ref()?
        .causes
        .iter()
        .flatten()
        .find(|c| c.reason.as_deref() == Some("ExitCode"))?
        .message
        .as_deref()?
        .parse()
        .ok()
}

impl Sandboxes {
    /// Sandboxes in `namespace`, claimed from warm pool `pool`, each running for at most `limit`,
    /// each ready once it can't reach `cluster_dns`, cluster DNS's Service, and each ended when
    /// `stopping` is cancelled.
    pub fn new(
        client: Client,
        namespace: &str,
        pool: String,
        limit: Duration,
        cluster_dns: IpAddr,
        stopping: CancellationToken,
    ) -> Self {
        let resource = |kind: &str| {
            ApiResource::from_gvk(&GroupVersionKind::gvk(
                if kind == "Sandbox" {
                    "agents.x-k8s.io"
                } else {
                    "extensions.agents.x-k8s.io"
                },
                "v1beta1",
                kind,
            ))
        };
        Self {
            claims: Api::namespaced_with(client.clone(), namespace, &resource("SandboxClaim")),
            backing: Api::namespaced_with(client.clone(), namespace, &resource("Sandbox")),
            pods: Api::namespaced(client, namespace),
            pool,
            limit,
            cluster_dns: SocketAddr::new(cluster_dns, 53),
            stopping,
        }
    }

    /// Runs `code` in a sandbox of its own, then deletes the sandbox, whatever happened: when the
    /// run ends, when `cancelled` fires, when the runner stops, or when the call is dropped.
    pub async fn run(
        &self,
        language: Language,
        code: &str,
        caller: CallerKind,
        cancelled: &CancellationToken,
    ) -> Result<Ran, Failed> {
        // A ready sandbox is one that can't reach cluster DNS, which shows its NetworkPolicy
        // applies only while cluster DNS answers.
        let answers = tokio::time::timeout(API_TIMEOUT, TcpStream::connect(self.cluster_dns)).await;
        if !matches!(answers, Ok(Ok(_))) {
            return Err(Failed(
                "cluster DNS doesn't answer, so a sandbox can't show it's cut off; nothing ran"
                    .to_owned(),
            ));
        }
        let mut suffix = [0u8; 8];
        SystemRandom::new()
            .fill(&mut suffix)
            .map_err(|_| Failed("no randomness for a sandbox's name".to_owned()))?;
        let name = format!("run-{}", hex::encode(suffix));
        let shutdown = k8s_openapi::jiff::Timestamp::now()
            .checked_add(self.limit + START_TIMEOUT + CLAIM_MARGIN)
            .map_err(|_| Failed("the clock is out of range".to_owned()))?;
        let object: DynamicObject = serde_json::from_value(json!({
            "apiVersion": "extensions.agents.x-k8s.io/v1beta1",
            "kind": "SandboxClaim",
            "metadata": {"name": name, "labels": {"app.kubernetes.io/managed-by": "l8s-code-runner"}},
            "spec": {
                "warmPoolRef": {"name": self.pool},
                "additionalPodMetadata": {"labels": {CallerKind::LABEL: caller.as_str()}},
                "lifecycle": {"shutdownTime": shutdown.to_string(), "shutdownPolicy": "Delete"},
            },
        }))
        .map_err(|_| Failed("a claim didn't build".to_owned()))?;
        // Armed before the create, so a call dropped while its claim is made still deletes it.
        let mut claim = Claim {
            claims: self.claims.clone(),
            name,
        };
        let claimed = Instant::now();
        tokio::time::timeout(
            API_TIMEOUT,
            self.claims.create(&PostParams::default(), &object),
        )
        .await
        .map_err(|_| Failed("claiming a sandbox took too long".to_owned()))?
        .map_err(|e| Failed(format!("claiming a sandbox failed: {}", api_failure(&e))))?;
        let ran = tokio::select! {
            ran = Box::pin(self.run_claimed(&claim.name, claimed, language, code)) => ran,
            () = cancelled.cancelled() => Err(Failed("the call was cancelled".to_owned())),
            () = self.stopping.cancelled() => {
                Err(Failed("the code runner is stopping; try again shortly".to_owned()))
            }
        };
        claim.delete().await;
        ran
    }

    /// The pod of claim `name`'s sandbox, once it's ready.
    async fn ready_pod(&self, name: &str) -> Result<String, Failed> {
        let ready = |claim: Option<&DynamicObject>| {
            claim
                .and_then(|c| c.data.pointer("/status/conditions"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|c| c["type"] == "Ready" && c["status"] == "True")
        };
        let Ok(waited) = tokio::time::timeout(
            START_TIMEOUT,
            await_condition(self.claims.clone(), name, ready),
        )
        .await
        else {
            // agent-sandbox says why in the claim's Ready condition, such as a label it refuses.
            let read = tokio::time::timeout(API_TIMEOUT, self.claims.get(name)).await;
            let why = read.ok().and_then(Result::ok).and_then(|claim| {
                claim
                    .data
                    .pointer("/status/conditions")?
                    .as_array()?
                    .iter()
                    .find(|c| c["type"] == "Ready")?
                    .get("message")?
                    .as_str()
                    .map(str::to_owned)
            });
            return Err(Failed(format!(
                "the sandbox didn't start in time: {}",
                why.unwrap_or_else(|| "agent-sandbox gave no reason".to_owned())
            )));
        };
        let claim = waited
            .map_err(|_| Failed("watching the sandbox's start failed".to_owned()))?
            .ok_or_else(|| Failed("the sandbox's claim went away".to_owned()))?;
        let sandbox = claim
            .data
            .pointer("/status/sandbox/name")
            .and_then(Value::as_str)
            .ok_or_else(|| Failed("the claim names no sandbox".to_owned()))?;
        let sandbox = tokio::time::timeout(API_TIMEOUT, self.backing.get(sandbox))
            .await
            .map_err(|_| Failed("reading the sandbox took too long".to_owned()))?
            .map_err(|e| Failed(format!("reading the sandbox failed: {}", api_failure(&e))))?;
        let pod = sandbox
            .annotations()
            .get(POD_NAME)
            .cloned()
            .unwrap_or_else(|| sandbox.name_any());
        Ok(pod)
    }

    async fn run_claimed(
        &self,
        name: &str,
        claimed: Instant,
        language: Language,
        code: &str,
    ) -> Result<Ran, Failed> {
        let pod = self.ready_pod(name).await?;
        let started_in = claimed.elapsed();
        let attach = AttachParams::default()
            .stdin(true)
            .stdout(true)
            .stderr(true);
        let started = self
            .pods
            .exec(&pod, language.command().iter().copied(), &attach);
        let mut process = tokio::time::timeout(API_TIMEOUT, started)
            .await
            .map_err(|_| Failed("starting the program took too long".to_owned()))?
            .map_err(|e| Failed(format!("starting the program failed: {}", api_failure(&e))))?;
        let (Some(mut stdin), Some(stdout), Some(stderr), Some(status)) = (
            process.stdin(),
            process.stdout(),
            process.stderr(),
            process.take_status(),
        ) else {
            return Err(Failed("the program's streams didn't open".to_owned()));
        };
        let program = code.as_bytes().to_vec();
        let mut kept_out = Output::default();
        let mut kept_err = Output::default();
        let finished = tokio::time::timeout(self.limit, async {
            let (_, read_out, read_err, status) = tokio::join!(
                async move {
                    stdin.write_all(&program).await?;
                    stdin.shutdown().await
                },
                kept_out.read(stdout),
                kept_err.read(stderr),
                status,
            );
            read_out.and(read_err).ok().and(status)
        })
        .await;
        match finished {
            Ok(Some(status)) => Ok(Ran {
                exit_code: exit_code(&status),
                timed_out: false,
                stdout: kept_out,
                stderr: kept_err,
                started_in,
            }),
            Ok(None) => Err(Failed("the program's streams broke".to_owned())),
            Err(_) => Ok(Ran {
                exit_code: None,
                timed_out: true,
                stdout: kept_out,
                stderr: kept_err,
                started_in,
            }),
        }
    }
}

/// A sandbox's claim, deleted by `delete`, or else when it's dropped, as a call is when its client
/// goes away. It stays armed until a delete succeeds, finds the claim gone, or runs out of tries.
struct Claim {
    claims: Api<DynamicObject>,
    name: String,
}

impl Claim {
    async fn delete(&mut self) {
        for attempt in 1..=DELETE_ATTEMPTS {
            let deleted = tokio::time::timeout(
                API_TIMEOUT,
                self.claims.delete(&self.name, &DeleteParams::default()),
            )
            .await;
            let failure = match deleted {
                Ok(Ok(_)) => break,
                Ok(Err(kube::Error::Api(status))) if status.code == 404 => break,
                Ok(Err(error)) => api_failure(&error),
                Err(_) => format!("no answer within {} s", API_TIMEOUT.as_secs()),
            };
            if attempt == DELETE_ATTEMPTS {
                tracing::warn!(
                    claim = self.name,
                    error = failure,
                    "deleting a sandbox failed; agent-sandbox deletes it at its shutdown time"
                );
            } else {
                tokio::time::sleep(DELETE_RETRY).await;
            }
        }
        self.name.clear();
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if self.name.is_empty() {
            return;
        }
        let mut dropped = Claim {
            claims: self.claims.clone(),
            name: std::mem::take(&mut self.name),
        };
        tokio::spawn(async move { dropped.delete().await });
    }
}

/// A failed call to the API server, without its message, which can name the program.
fn api_failure(error: &kube::Error) -> String {
    match error {
        kube::Error::Api(status) => format!("{} {}", status.code, status.reason),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use http_body_util::Full;
    use hyper::body::{Bytes, Incoming};
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{StatusCause, StatusDetails};

    use super::*;

    #[tokio::test]
    async fn output_keeps_its_first_bytes_and_counts_the_rest() {
        let long = vec![b'x'; MAX_OUTPUT + 10];
        let mut output = Output::default();
        output.read(long.as_slice()).await.unwrap();
        assert_eq!(output.kept.len(), MAX_OUTPUT);
        assert_eq!(output.total, MAX_OUTPUT + 10);
        let mut short = Output::default();
        short.read(&b"hello\n"[..]).await.unwrap();
        assert_eq!((short.kept.as_slice(), short.total), (&b"hello\n"[..], 6));
    }

    #[test]
    fn an_exec_status_gives_the_programs_exit_code() {
        let failed = Status {
            status: Some("Failure".to_owned()),
            reason: Some("NonZeroExitCode".to_owned()),
            details: Some(StatusDetails {
                causes: Some(vec![StatusCause {
                    reason: Some("ExitCode".to_owned()),
                    message: Some("3".to_owned()),
                    ..StatusCause::default()
                }]),
                ..StatusDetails::default()
            }),
            ..Status::default()
        };
        assert_eq!(exit_code(&failed), Some(3));
        let succeeded = Status {
            status: Some("Success".to_owned()),
            ..Status::default()
        };
        assert_eq!(exit_code(&succeeded), Some(0));
        assert_eq!(exit_code(&Status::default()), None);
    }

    /// An API server that answers each request with the next of `statuses`, as a Kubernetes
    /// `Status`, and counts the requests.
    async fn api_server(statuses: Vec<u16>) -> (Api<DynamicObject>, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let served = Arc::new(AtomicUsize::new(0));
        tokio::spawn({
            let served = served.clone();
            async move {
                loop {
                    let (socket, _) = listener.accept().await.unwrap();
                    let served = served.clone();
                    let statuses = statuses.clone();
                    let service = service_fn(move |_: http::Request<Incoming>| {
                        let n = served.fetch_add(1, Ordering::SeqCst);
                        let code = statuses.get(n).copied().unwrap_or(500);
                        let body = json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
                                          "code": code, "reason": "Test", "message": "test"});
                        let mut answer =
                            http::Response::new(Full::new(Bytes::from(body.to_string())));
                        *answer.status_mut() = http::StatusCode::from_u16(code).unwrap();
                        std::future::ready(Ok::<_, std::convert::Infallible>(answer))
                    });
                    tokio::spawn(
                        hyper::server::conn::http1::Builder::new()
                            .serve_connection(TokioIo::new(socket), service),
                    );
                }
            }
        });
        let client = Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap();
        let resource = ApiResource::from_gvk(&GroupVersionKind::gvk(
            "extensions.agents.x-k8s.io",
            "v1beta1",
            "SandboxClaim",
        ));
        (Api::namespaced_with(client, "sandboxes", &resource), served)
    }

    #[tokio::test]
    async fn a_claim_is_deleted_until_it_is_gone_or_the_tries_run_out() {
        for (statuses, tries) in [(vec![500, 404], 2), (vec![500, 500, 500, 500], 3)] {
            let (claims, served) = api_server(statuses).await;
            let mut claim = Claim {
                claims,
                name: "run-1".to_owned(),
            };
            claim.delete().await;
            assert_eq!(served.load(Ordering::SeqCst), tries);
            assert!(claim.name.is_empty(), "disarmed once done");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_delete_the_api_server_never_answers_gives_up_in_bounded_time() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                held.push(listener.accept().await.unwrap());
            }
        });
        let client = Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap();
        let resource = ApiResource::from_gvk(&GroupVersionKind::gvk(
            "extensions.agents.x-k8s.io",
            "v1beta1",
            "SandboxClaim",
        ));
        let mut claim = Claim {
            claims: Api::namespaced_with(client, "sandboxes", &resource),
            name: "run-1".to_owned(),
        };
        let started = Instant::now();
        claim.delete().await;
        let took = started.elapsed();

        assert_eq!(claim.name, "");
        assert!(
            took >= API_TIMEOUT * DELETE_ATTEMPTS
                && took < (API_TIMEOUT + DELETE_RETRY) * DELETE_ATTEMPTS + Duration::from_secs(5),
            "{took:?}"
        );
    }

    #[tokio::test]
    async fn a_dropped_claim_is_deleted_still() {
        let (claims, served) = api_server(vec![200]).await;
        drop(Claim {
            claims,
            name: "run-1".to_owned(),
        });
        for _ in 0..50 {
            if served.load(Ordering::SeqCst) == 1 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("a dropped claim wasn't deleted");
    }

    #[tokio::test]
    async fn a_run_the_runner_stops_during_ends_and_deletes_its_claim() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let methods = Arc::new(Mutex::new(Vec::new()));
        tokio::spawn({
            let methods = methods.clone();
            async move {
                loop {
                    let (socket, _) = listener.accept().await.unwrap();
                    let methods = methods.clone();
                    // A claim is created, and its sandbox never starts.
                    let service = service_fn(move |request: http::Request<Incoming>| {
                        let method = request.method().clone();
                        methods.lock().unwrap().push(method.clone());
                        async move {
                            if method == http::Method::GET {
                                std::future::pending::<()>().await;
                            }
                            let claim = json!({"apiVersion": "extensions.agents.x-k8s.io/v1beta1",
                                               "kind": "SandboxClaim", "metadata": {"name": "run-1"}});
                            let mut answer =
                                http::Response::new(Full::new(Bytes::from(claim.to_string())));
                            if method == http::Method::POST {
                                *answer.status_mut() = http::StatusCode::CREATED;
                            }
                            Ok::<_, std::convert::Infallible>(answer)
                        }
                    });
                    tokio::spawn(
                        hyper::server::conn::http1::Builder::new()
                            .serve_connection(TokioIo::new(socket), service),
                    );
                }
            }
        });
        let client = Client::try_from(kube::Config::new(
            format!("http://{address}").parse().unwrap(),
        ))
        .unwrap();
        let stopping = CancellationToken::new();
        let mut sandboxes = Sandboxes::new(
            client,
            "sandboxes",
            "code-runner".to_owned(),
            Duration::from_secs(30),
            address.ip(),
            stopping.clone(),
        );
        sandboxes.cluster_dns = address;
        let run = tokio::spawn(async move {
            sandboxes
                .run(
                    Language::Shell,
                    "true",
                    CallerKind::Unknown,
                    &CancellationToken::new(),
                )
                .await
        });
        for _ in 0..50 {
            if methods.lock().unwrap().contains(&http::Method::GET) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        stopping.cancel();
        let Err(Failed(why)) = tokio::time::timeout(Duration::from_secs(5), run)
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("a run the runner stopped during ran");
        };
        assert!(why.contains("stopping"), "{why}");
        let methods = methods.lock().unwrap();
        assert_eq!(methods.first(), Some(&http::Method::POST), "{methods:?}");
        assert_eq!(methods.last(), Some(&http::Method::DELETE), "{methods:?}");
    }

    #[test]
    fn languages_are_python_and_shell() {
        assert_eq!(Language::parse("python"), Some(Language::Python));
        assert_eq!(Language::parse("shell"), Some(Language::Shell));
        assert_eq!(Language::parse("node"), None);
    }
}
