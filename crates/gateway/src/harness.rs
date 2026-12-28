//! What the gateway's tests share: control's caches as its watches fill them, a gateway over them,
//! and its engines' listeners.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use control::crd::{
    Checkpoint, Model, ModelDeployment, ModelDeploymentSpec, ModelSpec, ServiceRef, Session,
    SessionSpec, Tool, User, UserSpec,
};
use control::{Control, DEFAULT_MAX_SESSION_LIFETIME, KeyHash, Stores, ThinkingSwitch};
use http::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use http::{HeaderValue, Request, Response, StatusCode};
use http_body::Frame;
use http_body_util::{BodyExt, Full};
use k8s_openapi::api::core::v1::{Node, NodeCondition, NodeSpec, NodeStatus};
use k8s_openapi::api::discovery::v1::{Endpoint, EndpointConditions, EndpointPort, EndpointSlice};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
use k8s_openapi::jiff::{SignedDuration, Timestamp};
use kube::Resource;
use kube::runtime::reflector::store::Writer;
use kube::runtime::{reflector, watcher};
use rustls::pki_types::pem::PemObject;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::fields::{Route, check, check_form, for_engine};
use crate::stream::{End, Passed};

use crate::*;

pub(crate) const NAMESPACE: &str = "lemonade";
pub(crate) const KEY: &str = "l8s-test";
pub(crate) const OTHER_KEY: &str = "l8s-test-other";
pub(crate) const IDLE: Duration = Duration::from_secs(60);
pub(crate) const ROOMY: u32 = 1 << 30;
pub(crate) const PARALLEL: usize = 4;
/// The chart's defaults.
pub(crate) const HEADERS_TIMEOUT: Duration = Duration::from_secs(600);
pub(crate) const SLOT_WAIT: Duration = Duration::from_secs(300);
pub(crate) const HOLD: Duration = Duration::from_secs(120);

/// A gateway's settings as the chart's defaults give them, with a roomy body budget.
pub(crate) fn config() -> Config {
    Config {
        lemonade_key: "lemonade-key".to_owned(),
        body_budget: ROOMY,
        idle_timeout: IDLE,
        headers_timeout: HEADERS_TIMEOUT,
        slot_wait: SLOT_WAIT,
        hold: HOLD,
        engine_parallel: PARALLEL,
        tools: None,
    }
}

/// A body that declares `length` bytes, as hyper's does from a Content-Length, and never sends
/// them; `polled` is set once it's read.
pub(crate) struct Stalled {
    pub(crate) length: u64,
    pub(crate) polled: Arc<AtomicBool>,
}

impl Stalled {
    pub(crate) fn new(length: u64) -> Self {
        Self {
            length,
            polled: Arc::default(),
        }
    }
}

impl http_body::Body for Stalled {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.polled.store(true, Ordering::SeqCst);
        Poll::Pending
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(self.length)
    }
}

pub(crate) fn tracked<B>(inner: B) -> (Passed<B>, Arc<StdMutex<Vec<bool>>>) {
    streamed(inner, IDLE, false)
}

/// An event stream read from `inner`, silent at most `timeout`, with pings if `pings`, and
/// whether each end was whole.
pub(crate) fn streamed<B>(
    inner: B,
    timeout: Duration,
    pings: bool,
) -> (Passed<B>, Arc<StdMutex<Vec<bool>>>) {
    let ends = Arc::new(StdMutex::new(Vec::new()));
    let seen = Arc::clone(&ends);
    let end: End = Box::new(move |ended| {
        seen.lock().unwrap().push(ended.whole);
        Ok(())
    });
    let body = Passed::new(inner, timeout, None, Some(end)).events("Qwen3-0.6B".to_owned(), pings);
    (body, ends)
}

/// What a log writer has written so far.
#[derive(Clone, Default)]
pub(crate) struct Captured(pub(crate) Arc<StdMutex<Vec<u8>>>);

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
pub(crate) fn log_json<W>(writer: W) -> (tracing::Dispatch, tracing::subscriber::DefaultGuard)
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

pub(crate) fn meta(name: &str) -> ObjectMeta {
    ObjectMeta {
        name: Some(name.to_owned()),
        namespace: Some(NAMESPACE.to_owned()),
        uid: Some(format!("uid-{name}")),
        creation_timestamp: Some(Time(Timestamp::now())),
        ..ObjectMeta::default()
    }
}

pub(crate) fn put<K: Resource<DynamicType = ()> + Clone>(writer: &mut Writer<K>, object: K) {
    writer.apply_watcher_event(&watcher::Event::Apply(object));
}

/// Control with caches as its watches fill them: alice, cleared for finance, holds a finance
/// session under `KEY`, and engine-finance serves model Qwen3-0.6B to finance, ready behind
/// Service lemonade-lemonade on node-a, at the returned listener's address.
pub(crate) fn control() -> (Control, Writer<Session>, std::net::TcpListener) {
    let (control, sessions, _models, mut engines) = hosts(1);
    (control, sessions, engines.remove(0))
}

/// `control()` over `count` hosts: from the second on, engine-finance-1 and onward serve the
/// same model to finance on node-1 and onward, each behind a Service of its own at its own
/// listener, and alice holds a second finance session, under `OTHER_KEY`; with the writers of
/// its sessions and models.
pub(crate) fn hosts(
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
        kube::Client::try_from(kube::Config::new("http://127.0.0.1:1".parse().unwrap())).unwrap();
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
            deployment.spec.engine_service = ServiceRef {
                name: service.clone(),
            };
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
pub(crate) fn world(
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
        kube::Client::try_from(kube::Config::new("http://127.0.0.1:1".parse().unwrap())).unwrap();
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
        deployment.spec.engine_service = ServiceRef {
            name: service.clone(),
        };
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

/// `control()` with its one engine's endpoint not ready, and the writer of its
/// `EndpointSlice` and the slice, for a test to make it ready, and of its `ModelDeployment`s
/// and `Model`s.
pub(crate) fn unready() -> (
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
        kube::Client::try_from(kube::Config::new("http://127.0.0.1:1".parse().unwrap())).unwrap();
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
pub(crate) fn unlisted() -> Control {
    let client =
        kube::Client::try_from(kube::Config::new("http://127.0.0.1:1".parse().unwrap())).unwrap();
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

pub(crate) fn objects(port: u16) -> (User, Session, Model, ModelDeployment, Node, EndpointSlice) {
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
            recipe_options: None,
            labels: Vec::new(),
            source: "huggingface".to_owned(),
            checkpoints: BTreeMap::from([(
                "main".to_owned(),
                Checkpoint {
                    checkpoint: "unsloth/Qwen3-0.6B-GGUF:Q4_0".to_owned(),
                    files: BTreeMap::from([("Qwen3-0.6B-Q4_0.gguf".to_owned(), "ab".repeat(32))]),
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
            engine_service: ServiceRef {
                name: "lemonade-lemonade".to_owned(),
            },
            host_kind: None,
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
pub(crate) fn gateway_and_engine(
    control: Control,
    engine: std::net::TcpListener,
) -> (Arc<Gateway>, tokio::net::TcpListener) {
    let gateway = Arc::new(Gateway::new(control, config()));
    (gateway, tokio::net::TcpListener::from_std(engine).unwrap())
}

/// A request the gateway sent on `socket`, through the last chunk of its body.
pub(crate) async fn received(socket: &mut tokio::net::TcpStream) -> String {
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

/// Sends a chat request under `key` and returns the call, and on `engines`, which engine took
/// it and its open socket.
pub(crate) async fn chat_on(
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

pub(crate) async fn answer(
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

/// A Lemonade at `engine` that has registered engine-finance, lists the models it has loaded,
/// loads one when asked, and answers chat; returns the loads it was asked for.
pub(crate) fn lemonade(engine: tokio::net::TcpListener) -> Arc<StdMutex<Vec<String>>> {
    let asked = Arc::new(StdMutex::new(Vec::new()));
    let loaded = Arc::new(StdMutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&asked);
    tokio::spawn(async move {
        loop {
            let (socket, _) = engine.accept().await.unwrap();
            let (asked, loaded) = (Arc::clone(&seen), Arc::clone(&loaded));
            let service =
                hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| {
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
                                let name =
                                    serde_json::from_slice::<Value>(&body).unwrap()["model_name"]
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
                });
            tokio::spawn(
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(socket), service),
            );
        }
    });
    asked
}

/// Sends a speech request, and returns the call and the engine's socket once the engine has
/// read it.
pub(crate) async fn speak(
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
pub(crate) fn answer_with(
    mut socket: tokio::net::TcpStream,
    answer_type: &str,
    length: usize,
) -> Bytes {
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

/// A gateway with `slot_wait` and `hold`, whose one engine's one slot a stream holds: the
/// stream's engine socket, its collected body, the control, the engine's listener, its address,
/// and the writers of its deployments and models.
pub(crate) async fn held_by_a_stream(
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
    let gateway = Arc::new(Gateway::new(
        control.clone(),
        Config {
            engine_parallel: 1,
            slot_wait,
            hold,
            ..config()
        },
    ));
    let streamed = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#;
    let holder = tokio::spawn(
        gateway
            .clone()
            .handle(chat(KEY, "/v1/chat/completions", streamed)),
    );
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
pub(crate) async fn waits_at(gateway: &Gateway, engine: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while waiting(gateway, engine) < 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no request waited for a slot of {engine}"));
}

/// The audit lines in `logged` that name `event`.
pub(crate) fn audited(logged: &Captured, event: &str) -> usize {
    String::from_utf8_lossy(&logged.0.lock().unwrap())
        .lines()
        .filter(|line| line.contains(&format!(r#""{event}""#)))
        .count()
}

/// A chat request under `key` with `body`.
pub(crate) fn sized(key: &str, body: impl Into<Bytes>) -> Request<Full<Bytes>> {
    Request::post("/v1/chat/completions")
        .header(AUTHORIZATION, format!("Bearer {key}"))
        .body(Full::new(body.into()))
        .unwrap()
}

/// Fills `engine`'s slots with requests under `key` that it takes and never answers, and
/// returns them with their sockets.
pub(crate) async fn fill(
    gateway: &Arc<Gateway>,
    engine: &tokio::net::TcpListener,
    key: &str,
) -> Vec<(
    tokio::task::JoinHandle<Result<Response<Body>, Infallible>>,
    tokio::net::TcpStream,
)> {
    let mut held = Vec::new();
    for _ in 0..gateway.config.engine_parallel {
        let call = tokio::spawn(
            gateway
                .clone()
                .handle(chat(key, "/v1/chat/completions", CHAT)),
        );
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        held.push((call, socket));
    }
    held
}

/// Sends `requests` to the engine-finance that `fill` filled, and returns them once all wait for
/// its slots.
pub(crate) async fn queue(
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
pub(crate) fn waiting(gateway: &Gateway, engine: &str) -> usize {
    gateway
        .waits
        .lock()
        .get(engine)
        .map_or(0, |w| w.waiting.values().sum())
}

/// Answers a request `engine` takes, and returns its client's status.
pub(crate) async fn answered(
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

/// Asserts that what `logged` holds past its first `at` bytes has one audit line that
/// forbids, for `code`, and moves `at` past it.
pub(crate) fn forbade_once(logged: &Captured, at: &mut usize, code: &str) {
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
pub(crate) async fn refusal_code(response: Response<Body>) -> String {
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

pub(crate) fn chat(key: &str, path: &str, body: &'static str) -> Request<Full<Bytes>> {
    Request::post(path)
        .header(AUTHORIZATION, format!("Bearer {key}"))
        .body(Full::new(Bytes::from_static(body.as_bytes())))
        .unwrap()
}

pub(crate) const CHAT: &str = r#"{"model": "Qwen3-0.6B", "messages": []}"#;
/// A chat request of at least 64 bytes, which takes a budget of 128 whole while it's read.
pub(crate) const LONG_CHAT: &str =
    r#"{"model": "Qwen3-0.6B", "messages": [{"role": "user", "content": "hello"}]}"#;

pub(crate) async fn retry_after(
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

/// Waits until `ends` holds an end, for at most 5 s.
pub(crate) async fn ended(ends: &Arc<StdMutex<Vec<bool>>>) -> Vec<bool> {
    for _ in 0..500 {
        if !ends.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    ends.lock().unwrap().clone()
}

/// The gateway behind `serve_tls` on a free port of 127.0.0.1, with the CLI's test
/// certificate and `stall` as its write timeout, a client that trusts it, and the shutdown its
/// connection watches.
pub(crate) async fn front_door(
    gateway: &Arc<Gateway>,
    stall: Duration,
) -> (
    std::net::SocketAddr,
    tokio_rustls::TlsConnector,
    hyper_util::server::graceful::GracefulShutdown,
) {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../cli/tests/fixtures");
    let certificate = crate::transport::Reloading::new(
        fixtures.join("gateway.pem"),
        fixtures.join("gateway.key"),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(certificate.server_config().unwrap());
    let front = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = front.local_addr().unwrap();
    let graceful = hyper_util::server::graceful::GracefulShutdown::new();
    let watcher = graceful.watcher();
    let serving = Arc::clone(gateway);
    tokio::spawn(async move {
        let (stream, _) = front.accept().await.unwrap();
        crate::transport::serve_tls(stream, stall, &acceptor, serving, watcher).await;
    });
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(
            rustls::pki_types::CertificateDer::from_pem_file(fixtures.join("gateway.pem")).unwrap(),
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

pub(crate) fn passed<B>(inner: B, refuse: bool) -> (Passed<B>, Arc<StdMutex<Vec<bool>>>) {
    let ends = Arc::new(StdMutex::new(Vec::new()));
    let seen = Arc::clone(&ends);
    let end: End = Box::new(move |ended| {
        seen.lock().unwrap().push(ended.whole);
        if refuse {
            Err("refused".into())
        } else {
            Ok(())
        }
    });
    (Passed::new(inner, IDLE, None, Some(end)), ends)
}

pub(crate) fn sent(route: Route, body: &Value) -> Value {
    let bytes = body.to_string();
    let checked = check(route, bytes.as_bytes()).unwrap();
    serde_json::from_slice(&checked.body_for("user.engine")).unwrap()
}

/// What reaches an engine of a model whose thinking is optional, with Qwen3.6's card's sampling.
pub(crate) fn sent_switching(route: Route, body: &Value) -> Value {
    let switch = ThinkingSwitch {
        off: json!({"temperature": 0.7, "top_p": 0.8, "presence_penalty": 1.5})
            .as_object()
            .unwrap()
            .clone(),
        on: json!({"temperature": 1.0, "top_p": 0.95, "presence_penalty": 1.5})
            .as_object()
            .unwrap()
            .clone(),
    };
    let bytes = body.to_string();
    let checked = check(route, bytes.as_bytes()).unwrap();
    let sent = checked.body_for("user.engine");
    serde_json::from_slice(&for_engine(route, &sent, "user.engine", Some(&switch)).unwrap())
        .unwrap()
}

pub(crate) fn check_refused(route: Route, body: &str) -> &'static str {
    match check(route, body.as_bytes()) {
        Ok(_) => "",
        Err(refusal) => refusal.code,
    }
}

pub(crate) fn form(boundary: &str, parts: &[(&str, Option<&str>, &[u8])]) -> Bytes {
    let mut out = Vec::new();
    for (name, file, data) in parts {
        out.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"").as_bytes(),
        );
        if let Some(file) = file {
            out.extend_from_slice(
                format!("; filename=\"{file}\"\r\nContent-Type: audio/wav").as_bytes(),
            );
        }
        out.extend_from_slice(b"\r\n\r\n");
        out.extend_from_slice(data);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    Bytes::from(out)
}

pub(crate) async fn form_refused(content_type: Option<&str>, body: Bytes) -> &'static str {
    match check_form(Route::Transcriptions, content_type, body).await {
        Ok(_) => "",
        Err(refusal) => refusal.code,
    }
}

/// llama-server's timings, as it adds them to an answer's last event or, with
/// `timings_per_token`, to every event.
pub(crate) const TIMINGS: &str = r#"{"cache_n":2092,"prompt_n":1,"prompt_ms":17.0,"prompt_per_token_ms":17.0,"prompt_per_second":58.8,"predicted_n":3,"predicted_ms":30.1,"predicted_per_token_ms":10.0,"predicted_per_second":99.7}"#;
