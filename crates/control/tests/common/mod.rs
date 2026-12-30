#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex};

use control::crd::{
    Checkpoint, Model, ModelDeployment, ModelDeploymentSpec, ModelSpec, ServiceRef, Session,
    SessionSpec, Tool, User, UserSpec,
};
use control::policy::Denial;
use control::{
    Control, DEFAULT_MAX_SESSION_LIFETIME, ErrorCode, ErrorReply, KeyHash, Name, Stores,
};
use k8s_openapi::api::core::v1::{Node, NodeCondition, NodeSpec, NodeStatus};
use k8s_openapi::api::discovery::v1::{Endpoint, EndpointConditions, EndpointPort, EndpointSlice};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
use k8s_openapi::jiff::{SignedDuration, Timestamp};
use kube::runtime::reflector::{self, store::Writer};
use kube::runtime::watcher;
use kube::{Api, Client, Config, Resource};
use serde_json::Value;

pub const NAMESPACE: &str = "lemonade";
pub const DEPLOYMENT: &str = "engine-test";
pub const OTHER_DEPLOYMENT: &str = "engine-other";
pub const NODE: &str = "node-a";
pub const OTHER_NODE: &str = "node-b";
pub const MODEL: &str = "Qwen3-0.6B-GGUF";
/// The address every `endpoint_slice` lists, and with its port, the endpoint control routes to.
pub const ENDPOINT_ADDRESS: &str = "10.42.0.17";
pub const ENDPOINT: &str = "10.42.0.17:13305";

pub fn name(s: &str) -> Name {
    Name::new(s).unwrap()
}

/// What a gateway sends for an API key: its SHA-256.
pub fn key_hash(key: &str) -> KeyHash {
    KeyHash::of(key)
}

fn meta(name: &str, uid: &str) -> ObjectMeta {
    ObjectMeta {
        name: Some(name.to_owned()),
        namespace: Some(NAMESPACE.to_owned()),
        uid: Some(uid.to_owned()),
        ..ObjectMeta::default()
    }
}

/// A `User` as the API server holds it, with a UID of its own, which doesn't spell its name.
pub fn user(name: &str, clearance: &[&str]) -> User {
    user_with_uid(name, &hex::encode(name), clearance)
}

pub fn user_with_uid(name: &str, uid: &str, clearance: &[&str]) -> User {
    User {
        metadata: meta(name, uid),
        spec: UserSpec {
            clearance: clearance.iter().map(|c| (*c).to_owned()).collect(),
        },
    }
}

/// The `Session` control creates for `key`, owned by `owner`, with UID `session-<key>`, created
/// now and expiring in a day.
pub fn session(key: &str, owner: &User, label: &[&str]) -> Session {
    Session {
        metadata: ObjectMeta {
            creation_timestamp: Some(Time(Timestamp::now())),
            owner_references: owner.owner_ref(&()).map(|owner| vec![owner]),
            ..meta(&String::from(key_hash(key)), &format!("session-{key}"))
        },
        spec: SessionSpec {
            label: label.iter().map(|c| (*c).to_owned()).collect(),
            expires_at: Time(Timestamp::now() + SignedDuration::from_hours(24)),
            class: control::crd::Class::default(),
        },
    }
}

/// A model in Lemonade's terms, approved for `approved_for`.
pub fn model(name: &str, served: &str, approved_for: &[&str]) -> Model {
    Model {
        metadata: meta(name, &format!("uid-{name}")),
        spec: ModelSpec {
            engine: control::crd::EngineKind::Lemonade,
            routes: None,
            name: served.to_owned(),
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
            approved_for: approved_for.iter().map(|c| (*c).to_owned()).collect(),
            thinking: None,
            sampling: None,
            thinking_sampling: None,
        },
        status: None,
    }
}

/// An engine of model qwen3 on `node`, behind Service `<name>`.
pub fn deployment(name: &str, node: &str, trusted_for: &[&str]) -> ModelDeployment {
    ModelDeployment {
        metadata: meta(name, &format!("uid-{name}")),
        spec: ModelDeploymentSpec {
            slots: None,
            node: node.to_owned(),
            model: "qwen3".to_owned(),
            trusted_for: trusted_for.iter().map(|c| (*c).to_owned()).collect(),
            engine_service: ServiceRef {
                name: name.to_owned(),
            },
            host_kind: None,
        },
        status: None,
    }
}

/// A Kubernetes Node as the kubelet and `kubectl cordon` leave it.
pub fn node(name: &str, uid: &str, ready: bool, cordoned: bool) -> Node {
    Node {
        metadata: ObjectMeta {
            name: Some(name.to_owned()),
            uid: Some(uid.to_owned()),
            ..ObjectMeta::default()
        },
        spec: Some(NodeSpec {
            unschedulable: Some(cordoned),
            ..NodeSpec::default()
        }),
        status: Some(NodeStatus {
            conditions: Some(vec![NodeCondition {
                type_: "Ready".to_owned(),
                status: if ready { "True" } else { "False" }.to_owned(),
                ..NodeCondition::default()
            }]),
            ..NodeStatus::default()
        }),
    }
}

/// The `EndpointSlice` the `EndpointSlice` controller keeps for engine Service `service`, with
/// one endpoint on `node` that is ready or not.
pub fn endpoint_slice(service: &str, node: &str, ready: bool) -> EndpointSlice {
    EndpointSlice {
        metadata: ObjectMeta {
            labels: Some(BTreeMap::from([(
                "kubernetes.io/service-name".to_owned(),
                service.to_owned(),
            )])),
            ..meta(&format!("{service}-abcde"), &format!("uid-{service}-slice"))
        },
        address_type: "IPv4".to_owned(),
        endpoints: Some(vec![Endpoint {
            addresses: vec![ENDPOINT_ADDRESS.to_owned()],
            conditions: Some(EndpointConditions {
                ready: Some(ready),
                ..EndpointConditions::default()
            }),
            node_name: Some(node.to_owned()),
            ..Endpoint::default()
        }]),
        ports: Some(vec![EndpointPort {
            name: Some("http".to_owned()),
            port: Some(13305),
            ..EndpointPort::default()
        }]),
    }
}

pub fn put<K>(writer: &mut Writer<K>, object: K)
where
    K: Resource<DynamicType = ()> + Clone,
{
    writer.apply_watcher_event(&watcher::Event::Apply(object));
}

pub fn remove<K>(writer: &mut Writer<K>, object: K)
where
    K: Resource<DynamicType = ()> + Clone,
{
    writer.apply_watcher_event(&watcher::Event::Delete(object));
}

/// Control over caches filled by kube's own reflector writers, as its watches fill them, each
/// listed: alice (finance, legal) and bob (finance), each with a finance session under key
/// `key-a` and `key-b`; model qwen3 (served as `MODEL`, approved for finance and legal);
/// engine-test (finance) on node-a and engine-other (finance) on node-b, both Ready with ready
/// endpoints.
pub struct World {
    pub control: Control,
    pub users: Writer<User>,
    pub sessions: Writer<Session>,
    pub models: Writer<Model>,
    pub deployments: Writer<ModelDeployment>,
    pub nodes: Writer<Node>,
    pub endpoint_slices: Writer<EndpointSlice>,
    pub tools: Writer<Tool>,
}

impl World {
    /// Needs a Tokio runtime: it builds the client control creates sessions through, pointed at
    /// a port nothing listens on, since these tests write the caches themselves.
    pub fn new() -> Self {
        let (users, users_writer) = reflector::store();
        let (sessions, sessions_writer) = reflector::store();
        let (models, models_writer) = reflector::store();
        let (deployments, deployments_writer) = reflector::store();
        let (nodes, nodes_writer) = reflector::store();
        let (endpoint_slices, endpoint_slices_writer) = reflector::store();
        let (tools, tools_writer) = reflector::store();
        let client = Client::try_from(Config::new("http://127.0.0.1:1".parse().unwrap())).unwrap();
        let control = Control::new(
            Stores {
                users,
                sessions,
                models,
                deployments,
                nodes,
                endpoint_slices,
                tools,
            },
            Api::namespaced(client, NAMESPACE),
            NAMESPACE,
            DEFAULT_MAX_SESSION_LIFETIME,
        );
        control.observe::<User>(&Ok(watcher::Event::InitDone));
        control.observe::<Session>(&Ok(watcher::Event::InitDone));
        control.observe::<Model>(&Ok(watcher::Event::InitDone));
        control.observe::<ModelDeployment>(&Ok(watcher::Event::InitDone));
        control.observe::<Node>(&Ok(watcher::Event::InitDone));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        control.observe::<Tool>(&Ok(watcher::Event::InitDone));
        let mut world = Self {
            control,
            users: users_writer,
            sessions: sessions_writer,
            models: models_writer,
            deployments: deployments_writer,
            nodes: nodes_writer,
            endpoint_slices: endpoint_slices_writer,
            tools: tools_writer,
        };
        let alice = user("alice", &["finance", "legal"]);
        let bob = user("bob", &["finance"]);
        put(&mut world.sessions, session("key-a", &alice, &["finance"]));
        put(&mut world.sessions, session("key-b", &bob, &["finance"]));
        put(&mut world.users, alice);
        put(&mut world.users, bob);
        put(
            &mut world.models,
            model("qwen3", MODEL, &["finance", "legal"]),
        );
        for (deployment_name, node_name) in [(DEPLOYMENT, NODE), (OTHER_DEPLOYMENT, OTHER_NODE)] {
            put(
                &mut world.deployments,
                deployment(deployment_name, node_name, &["finance"]),
            );
            put(
                &mut world.nodes,
                node(node_name, &format!("uid-{node_name}"), true, false),
            );
            put(
                &mut world.endpoint_slices,
                endpoint_slice(deployment_name, node_name, true),
            );
        }
        world.register(&[DEPLOYMENT, OTHER_DEPLOYMENT]);
        world
    }

    /// Has the Lemonade behind every `endpoint_slice` register `deployments`, and nothing else, as
    /// the gateway reads it.
    pub fn register(&self, deployments: &[&str]) {
        self.control.registrations([(
            ENDPOINT.to_owned(),
            Some(deployments.iter().map(|d| (*d).to_owned()).collect()),
        )]);
    }
}

/// The policy's reason for a refused call.
pub fn denial<T: std::fmt::Debug>(result: Result<T, ErrorReply>) -> Denial {
    match result {
        Err(ErrorReply {
            denial: Some(denial),
            ..
        }) => denial,
        other => panic!("expected a denial, got {other:?}"),
    }
}

/// The code of a refused call.
pub fn code<T: std::fmt::Debug>(result: Result<T, ErrorReply>) -> ErrorCode {
    match result {
        Err(refused) => refused.code,
        Ok(other) => panic!("expected a refusal, got {other:?}"),
    }
}

/// What a JSON log writer has written so far.
#[derive(Clone, Default)]
pub struct Captured(Arc<Mutex<Vec<u8>>>);

impl io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Captured {
    /// Logs on this thread as the gateway does, one JSON object per line, into the returned
    /// buffer, until the guard drops.
    pub fn install() -> (Self, tracing::subscriber::DefaultGuard) {
        let captured = Self::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_current_span(false)
            .with_span_list(false)
            .with_writer(move || writer.clone())
            .finish();
        (captured, tracing::subscriber::set_default(subscriber))
    }

    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    /// Every audit line so far.
    pub fn audit(&self) -> Vec<Value> {
        self.text()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|line| line["target"] == "audit")
            .collect()
    }
}
