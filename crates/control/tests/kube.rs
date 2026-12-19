//! Control on a real API server; ignored by default. Run with
//!
//!     L8S_KUBECONFIG=<a test cluster's kubeconfig> cargo test -p control --test kube -- --ignored
//!
//! Applies control's CRDs from the code (server-side apply), and each test works in its own new
//! namespace `l8s-test-*`, deleted at the end. The first Ready node stands in for the
//! deployments' node and runs each engine as a pause pod behind a real Service, made ready or not
//! through a readiness gate, so the `EndpointSlice` controller writes what control reads.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use common::{Captured, DEPLOYMENT, MODEL, denial, deployment, key_hash, model, name, user};
use control::crd::{self, EngineKind, Model, ModelDeployment, Session, Tool, User};
use control::{Agentgateway, Answer, Control, DEFAULT_MAX_SESSION_LIFETIME, ErrorCode};
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Node, Pod, Secret, Service};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::api::rbac::v1::{ClusterRoleBinding, Role, RoleBinding};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
use k8s_openapi::jiff::{SignedDuration, Timestamp};
use kube::api::{
    ApiResource, DeleteParams, DynamicObject, ListParams, Patch, PatchParams, PostParams,
};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::core::GroupVersionKind;
use kube::discovery::{self, Scope};
use kube::runtime::wait::{await_condition, conditions};
use kube::{Api, Client, Config, Resource, ResourceExt};
use policy::Denial;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;

const SYNC_TIMEOUT: Duration = Duration::from_secs(30);
/// Room for the garbage collector of a fresh cluster to start and rediscover resources.
const COLLECTOR_TIMEOUT: Duration = Duration::from_secs(90);
/// As `STALE_AFTER`'s doc states: control behind an API server that stops answering refuses
/// within this.
const FAIL_CLOSED_WITHIN: Duration = Duration::from_secs(80);
/// Once it answers again: kube's watch backoff, at most 30 s and up to twice that with its
/// jitter, then a list.
const RECOVER_WITHIN: Duration = Duration::from_secs(90);
const CHART: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/chart/lemonnetes");
/// The chart's objects that grant rights, as `helm template` renders them for a release named
/// `l8s` with the gateway and tools.
const RBAC: &[&str] = &[
    "ServiceAccount",
    "Role",
    "RoleBinding",
    "ClusterRole",
    "ClusterRoleBinding",
];
/// The chart's admission policies, which limit what those rights allow.
const ADMISSION: &[&str] = &[
    "ValidatingAdmissionPolicy",
    "ValidatingAdmissionPolicyBinding",
];
/// Control's `ServiceAccount`, the gateway's, in a release named `l8s`.
const CONTROL_ACCOUNT: &str = "l8s-gateway";
/// The group the chart lets create sessions, and no one else.
const OPERATORS: &str = "l8s:operators";
const READY_GATE: &str = "l8s.lemonade-server.ai/test-ready";
const HOLD: &str = "l8s.lemonade-server.ai/test-hold";
const READY: [(&str, &str, &str); 2] = [
    ("Accepted", "True", "Applied"),
    ("Ready", "True", "EngineReady"),
];

/// A client for the test cluster, the CRDs installed, a fresh namespace and a Ready node.
struct Cluster {
    client: Client,
    config: Config,
    namespace: String,
    node: String,
}

async fn test_config() -> Config {
    let path = std::env::var("L8S_KUBECONFIG")
        .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
    Config::from_custom_kubeconfig(
        Kubeconfig::read_from(&path).unwrap(),
        &KubeConfigOptions::default(),
    )
    .await
    .unwrap()
}

/// `config`, acting as `user`, in `groups`.
fn impersonating(mut config: Config, user: &str, groups: &[&str]) -> Config {
    config.auth_info.impersonate = Some(user.to_owned());
    config.auth_info.impersonate_groups =
        (!groups.is_empty()).then(|| groups.iter().map(|g| (*g).to_owned()).collect());
    config
}

/// Polls `decide` until `wanted` holds of what it returns: a Session made outside control
/// reaches its cache a moment later.
async fn until_decided<T: std::fmt::Debug>(
    decide: impl Fn() -> T,
    wanted: impl Fn(&T) -> bool,
) -> T {
    let deadline = Instant::now() + SYNC_TIMEOUT;
    loop {
        let decided = decide();
        if wanted(&decided) {
            return decided;
        }
        assert!(Instant::now() < deadline, "never: {decided:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

impl Cluster {
    async fn connect() -> Self {
        let config = test_config().await;
        let config_for_impersonation = config.clone();
        let client = Client::try_from(config).unwrap();
        let crds = Api::<CustomResourceDefinition>::all(client.clone());
        for definition in crd::definitions() {
            let name = definition.name_any();
            crds.patch(
                &name,
                &PatchParams::apply("l8s-control-test").force(),
                &Patch::Apply(definition),
            )
            .await
            .unwrap();
            let established =
                await_condition(crds.clone(), &name, conditions::is_crd_established());
            tokio::time::timeout(SYNC_TIMEOUT, established)
                .await
                .unwrap_or_else(|_| panic!("{name} not established"))
                .unwrap();
        }
        let mut suffix = [0u8; 4];
        SystemRandom::new().fill(&mut suffix).unwrap();
        let namespace = format!("l8s-test-{}", hex::encode(suffix));
        Api::<Namespace>::all(client.clone())
            .create(
                &PostParams::default(),
                &serde_json::from_value(json!({"metadata": {"name": namespace}})).unwrap(),
            )
            .await
            .unwrap();
        let node = Api::<Node>::all(client.clone())
            .list(&ListParams::default())
            .await
            .unwrap()
            .items
            .into_iter()
            .find(|n| {
                n.status
                    .as_ref()
                    .and_then(|s| s.conditions.as_ref())
                    .is_some_and(|c| c.iter().any(|c| c.type_ == "Ready" && c.status == "True"))
            })
            .expect("a Ready node")
            .name_any();
        Self {
            client,
            config: config_for_impersonation,
            namespace,
            node,
        }
    }

    fn api<K>(&self) -> Api<K>
    where
        K: Resource<Scope = kube::core::NamespaceResourceScope, DynamicType = ()>,
    {
        Api::namespaced(self.client.clone(), &self.namespace)
    }

    /// `object` as a new object in this namespace: without the fixtures' UID.
    fn here<K>(&self, object: &K) -> K
    where
        K: Resource + Clone,
    {
        let mut object = object.clone();
        object.meta_mut().namespace = Some(self.namespace.clone());
        object.meta_mut().uid = None;
        object
    }

    /// Creates `object` in this namespace, as a new object.
    async fn create<K>(&self, object: &K) -> K
    where
        K: Resource<Scope = kube::core::NamespaceResourceScope, DynamicType = ()>
            + Clone
            + serde::Serialize
            + serde::de::DeserializeOwned
            + std::fmt::Debug,
    {
        self.api::<K>()
            .create(&PostParams::default(), &self.here(object))
            .await
            .unwrap()
    }

    /// Control watching this namespace as `config` says, once its caches have synced.
    async fn control(&self, config: Config) -> (Control, JoinSet<()>) {
        let (control, mut running) =
            Control::start(config, &self.namespace, DEFAULT_MAX_SESSION_LIFETIME, None).unwrap();
        tokio::time::timeout(SYNC_TIMEOUT, control.synced())
            .await
            .expect("control's caches never synced");
        // As a Lemonade behind each endpoint that has registered every engine routed to it, which
        // the gateway would read.
        let registering = control.clone();
        running.spawn(async move {
            loop {
                let mut by_endpoint: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
                for (engine, endpoint) in registering.engine_endpoints().unwrap_or_default() {
                    by_endpoint.entry(endpoint).or_default().insert(engine);
                }
                registering.registrations(by_endpoint.into_iter().map(|(e, n)| (e, Some(n))));
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
        (control, running)
    }

    /// Applies the chart's objects of `kinds` in this namespace, as `helm template` renders them
    /// for a release named `l8s` here, so these tests check the chart's own. Returns the
    /// cluster-scoped objects named for it, for `delete`.
    async fn apply(&self, kinds: &[&str]) -> Vec<(Api<DynamicObject>, String)> {
        let rendered = std::process::Command::new("helm")
            .args(["template", "l8s", CHART, "--namespace", &self.namespace])
            .args(["--show-only", "templates/gateway.yaml"])
            .args(["--show-only", "templates/cluster.yaml"])
            .args(["--show-only", "templates/operator.yaml"])
            .args(["--set", "gateway.image=example.com/l8s-gateway:test"])
            .args(["--set", "slimImage=example.com/l8s-lemonade:test"])
            .args(["--set", "node=node-a", "--set", "tools.enabled=true"])
            .args(["--set", "devices=null", "--set", "backend=cpu"])
            .args(["--set", "clusterDNS.serviceIP=10.96.0.10"])
            .args(["--set", "gateway.apiServer.cidrs={192.0.2.1/32}"])
            .args(["--set", "gateway.apiServer.ports={6443}"])
            .output()
            .expect("helm, which renders the chart");
        assert!(
            rendered.status.success(),
            "{}",
            String::from_utf8_lossy(&rendered.stderr)
        );
        let objects: Vec<Value> =
            serde_saphyr::from_multiple(&String::from_utf8(rendered.stdout).unwrap()).unwrap();
        let mut named = Vec::new();
        for item in objects {
            // Leaves out what the tests don't install, and the sandboxes' namespace's objects.
            if !kinds.contains(&item["kind"].as_str().unwrap_or_default())
                || item["metadata"]["namespace"]
                    .as_str()
                    .is_some_and(|n| n != self.namespace)
            {
                continue;
            }
            let object: DynamicObject = serde_json::from_value(item).unwrap();
            let kind = GroupVersionKind::try_from(object.types.as_ref().unwrap()).unwrap();
            let (resource, capabilities) =
                discovery::pinned_kind(&self.client, &kind).await.unwrap();
            let api = if capabilities.scope == Scope::Namespaced {
                Api::namespaced_with(self.client.clone(), &self.namespace, &resource)
            } else {
                Api::all_with(self.client.clone(), &resource)
            };
            api.patch(
                &object.name_any(),
                &PatchParams::apply("l8s-control-test").force(),
                &Patch::Apply(&object),
            )
            .await
            .unwrap();
            if capabilities.scope == Scope::Cluster && object.name_any().contains(&self.namespace) {
                named.push((api, object.name_any()));
            }
        }
        named
    }

    /// An engine on the test node: Service `name` in front of a pause pod whose readiness gate
    /// starts `ready` or not.
    async fn engine(&self, name: &str, ready: bool) {
        self.create(
            &serde_json::from_value::<Service>(json!({
                "metadata": {"name": name},
                "spec": {
                    "selector": {"l8s.lemonade-server.ai/test-engine": name},
                    "ports": [{"port": 8080}],
                },
            }))
            .unwrap(),
        )
        .await;
        self.create(
            &serde_json::from_value::<Pod>(json!({
                "metadata": {"name": name, "labels": {"l8s.lemonade-server.ai/test-engine": name}},
                "spec": {
                    "nodeName": self.node,
                    "readinessGates": [{"conditionType": READY_GATE}],
                    "containers": [{
                        "name": "engine",
                        // Every kind node holds its sandbox image, so nothing is pulled.
                        "image": "registry.k8s.io/pause:3.10",
                        "imagePullPolicy": "IfNotPresent",
                    }],
                },
            }))
            .unwrap(),
        )
        .await;
        self.set_ready(name, ready).await;
    }

    /// Sets the engine pod's readiness gate, which makes the pod Ready or not once it runs.
    async fn set_ready(&self, name: &str, ready: bool) {
        self.api::<Pod>()
            .patch_status(
                name,
                &PatchParams::default(),
                &Patch::Strategic(json!({"status": {"conditions": [{
                    "type": READY_GATE,
                    "status": if ready { "True" } else { "False" },
                }]}})),
            )
            .await
            .unwrap();
    }

    /// The system: model qwen3 (finance, legal), deployment engine-test (finance) on the Ready
    /// node behind engine `engine-test`, ready or not as `engine_ready`; users alice (finance,
    /// legal) and bob (finance), returned as created.
    async fn configure(&self, engine_ready: bool) -> [User; 2] {
        self.create(&model("qwen3", MODEL, &["finance", "legal"]))
            .await;
        self.create(&deployment(DEPLOYMENT, &self.node, &["finance"]))
            .await;
        self.engine(DEPLOYMENT, engine_ready).await;
        [
            self.create(&user("alice", &["finance", "legal"])).await,
            self.create(&user("bob", &["finance"])).await,
        ]
    }

    /// A session for `key`, owned by `owner` and expiring in a day, made through the API as an
    /// operator makes one, once control's cache shows it.
    async fn session(&self, control: &Control, key: &str, owner: &User, label: &[&str]) -> Session {
        let session = self.create(&common::session(key, owner, label)).await;
        until_decided(|| control.check_key(&key_hash(key)), Result::is_ok)
            .await
            .unwrap();
        session
    }

    async fn delete_namespace(self) {
        Api::<Namespace>::all(self.client)
            .delete(&self.namespace, &DeleteParams::default())
            .await
            .unwrap();
    }

    /// Waits until control's conditions in a `ModelDeployment`'s status are exactly `expected`,
    /// as (type, status, reason).
    async fn until_conditions(&self, name: &str, expected: [(&str, &str, &str); 2]) {
        let written = |deployment: Option<&ModelDeployment>| {
            deployment.and_then(|d| d.status.as_ref()).is_some_and(|s| {
                s.conditions
                    .iter()
                    .filter(|c| ["Accepted", "Ready"].contains(&c.type_.as_str()))
                    .map(|c| (c.type_.as_str(), c.status.as_str(), c.reason.as_str()))
                    .eq(expected)
            })
        };
        tokio::time::timeout(SYNC_TIMEOUT, await_condition(self.api(), name, written))
            .await
            .unwrap_or_else(|_| panic!("{name}'s status never became {expected:?}"))
            .unwrap();
    }

    /// Waits until control's conditions in a `Tool`'s status are exactly `expected`, as (type,
    /// status, reason).
    async fn until_tool_conditions(&self, name: &str, expected: [(&str, &str, &str); 2]) {
        let written = |tool: Option<&Tool>| {
            tool.and_then(|t| t.status.as_ref()).is_some_and(|s| {
                s.conditions
                    .iter()
                    .map(|c| (c.type_.as_str(), c.status.as_str(), c.reason.as_str()))
                    .eq(expected)
            })
        };
        tokio::time::timeout(SYNC_TIMEOUT, await_condition(self.api(), name, written))
            .await
            .unwrap_or_else(|_| panic!("{name}'s status never became {expected:?}"))
            .unwrap();
    }

    /// Waits until agentgateway's configuration in `ConfigMap` `l8s-agentgateway` has a route for each of
    /// `routes`' target lists.
    async fn until_tools_configured(&self, routes: Value) {
        let configured = |config: Option<&ConfigMap>| {
            config
                .and_then(|c| c.data.as_ref())
                .and_then(|d| d.get("config.yaml"))
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .is_some_and(|c| {
                    c["binds"][0]["listeners"][0]["routes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|r| &r["backends"][0]["mcp"]["targets"])
                        .eq(routes.as_array().into_iter().flatten())
                })
        };
        tokio::time::timeout(
            SYNC_TIMEOUT,
            await_condition(self.api(), "l8s-agentgateway", configured),
        )
        .await
        .unwrap_or_else(|_| panic!("agentgateway's configuration never had {routes}"))
        .unwrap();
    }

    /// Waits until `session` is deleted, by its UID; `what` says what didn't happen otherwise.
    async fn until_gone(&self, session: &Session, what: &str) {
        let uid = session.uid().unwrap();
        let name = session.name_any();
        let gone = await_condition(self.api::<Session>(), &name, conditions::is_deleted(&uid));
        tokio::time::timeout(SYNC_TIMEOUT, gone)
            .await
            .unwrap_or_else(|_| panic!("{what}"))
            .unwrap();
    }

    /// Waits until the garbage collector tracks Users and Sessions. It learns of new custom
    /// resources only when it next rediscovers resources, so on a fresh cluster it can miss a
    /// Session's owner for a while, and then delete the Session rather than orphan it.
    async fn until_collector_tracks_sessions(&self) {
        let owner = self.create(&user("collector-probe", &[])).await;
        let probe = self
            .create(&common::session("key-collector-probe", &owner, &[]))
            .await;
        self.api::<User>()
            .delete("collector-probe", &DeleteParams::background())
            .await
            .unwrap();
        let uid = probe.uid().unwrap();
        let name = probe.name_any();
        let collected = await_condition(self.api::<Session>(), &name, conditions::is_deleted(&uid));
        tokio::time::timeout(COLLECTOR_TIMEOUT, collected)
            .await
            .expect("the garbage collector never collected a Session")
            .unwrap();
    }

    /// Sets or clears the test finalizer that keeps `name` from going while it's deleted.
    async fn hold<K>(&self, name: &str, held: bool)
    where
        K: Resource<Scope = kube::core::NamespaceResourceScope, DynamicType = ()>
            + Clone
            + serde::de::DeserializeOwned
            + std::fmt::Debug,
    {
        let finalizers = if held { json!([HOLD]) } else { Value::Null };
        self.api::<K>()
            .patch(
                name,
                &PatchParams::default(),
                &Patch::Merge(json!({"metadata": {"finalizers": finalizers}})),
            )
            .await
            .unwrap();
    }
}

impl Cluster {
    /// Waits until the admission policy refuses whoever `config` acts as a session owned by
    /// `owner`, since a binding, like a Role, takes effect a moment after it's created. Returns
    /// the refusal.
    async fn until_admission_refuses(&self, config: Config, owner: &User) -> (u16, String) {
        let sessions =
            Api::<Session>::namespaced(Client::try_from(config).unwrap(), &self.namespace);
        let mut minted = self.here(&common::session("key-minted", owner, &["finance"]));
        minted.metadata.name = None;
        minted.metadata.generate_name = Some("minted-".to_owned());
        let deadline = Instant::now() + SYNC_TIMEOUT;
        loop {
            match sessions.create(&PostParams::default(), &minted).await {
                Err(kube::Error::Api(status))
                    if status.message.contains("ValidatingAdmissionPolicy") =>
                {
                    return (status.code, status.message);
                }
                Err(kube::Error::Api(status)) if status.code == 403 => {}
                Ok(accepted) => self
                    .api::<Session>()
                    .delete(&accepted.name_any(), &DeleteParams::default())
                    .await
                    .map(drop)
                    .unwrap(),
                Err(other) => panic!("{other:?}"),
            }
            assert!(
                Instant::now() < deadline,
                "the admission policy never took effect"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

/// A TCP relay between control and the API server, which a test cuts or stalls.
struct Relay {
    /// A config for the API server through the relay.
    config: Config,
    mode: watch::Sender<u8>,
    _running: JoinSet<()>,
}

impl Relay {
    const FORWARDING: u8 = 0;
    /// Drops every connection, and refuses new ones.
    const CUT: u8 = 1;
    /// Forwards nothing, in either direction, until it forwards again: an API server that
    /// stops answering, then answers on the same connections.
    const STALLED: u8 = 2;

    async fn to(cluster: &Cluster) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut config = cluster.config.clone();
        config.cluster_url = format!("https://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let upstream = cluster.config.cluster_url.authority().unwrap().to_string();
        let (mode, _) = watch::channel(Self::FORWARDING);
        let mut running = JoinSet::new();
        running.spawn({
            let mode = mode.clone();
            async move {
                let mut pumps = JoinSet::new();
                loop {
                    let (inbound, _) = listener.accept().await.unwrap();
                    if *mode.borrow() == Self::CUT {
                        continue;
                    }
                    let outbound = TcpStream::connect(&upstream).await.unwrap();
                    let (from_client, to_client) = inbound.into_split();
                    let (from_server, to_server) = outbound.into_split();
                    pumps.spawn(Self::pump(from_client, to_server, mode.subscribe()));
                    pumps.spawn(Self::pump(from_server, to_client, mode.subscribe()));
                }
            }
        });
        Self {
            config,
            mode,
            _running: running,
        }
    }

    /// Copies `from` to `to`, holding what arrives while stalled, until either closes or the
    /// relay is cut.
    async fn pump(mut from: OwnedReadHalf, mut to: OwnedWriteHalf, mut mode: watch::Receiver<u8>) {
        let mut buffer = vec![0; 16 * 1024];
        loop {
            let read = tokio::select! {
                read = from.read(&mut buffer) => read,
                _ = mode.wait_for(|m| *m == Self::CUT) => return,
            };
            let Ok(read @ 1..) = read else { return };
            let Ok(now) = mode.wait_for(|m| *m != Self::STALLED).await.map(|m| *m) else {
                return;
            };
            if now == Self::CUT || to.write_all(&buffer[..read]).await.is_err() {
                return;
            }
        }
    }

    fn set(&self, mode: u8) {
        self.mode.send_replace(mode);
    }
}

fn refusal(result: Result<impl std::fmt::Debug, kube::Error>) -> (u16, String) {
    match result {
        Err(kube::Error::Api(status)) => (status.code, status.message),
        other => panic!("expected the API server to refuse, got {other:?}"),
    }
}

/// Opens a request for `key` and starts it on the engine.
fn started(control: &Control, key: &str) -> u64 {
    let request = control
        .open_request(&key_hash(key), Some(&name(MODEL)), None)
        .unwrap()
        .request;
    control
        .dispatch(&key_hash(key), request, &name(DEPLOYMENT))
        .unwrap();
    request
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn the_api_server_enforces_the_crd_rules() {
    let cluster = Cluster::connect().await;

    let (code, message) = refusal(
        cluster
            .api::<User>()
            .create(
                &PostParams::default(),
                &User::new(
                    "mallory",
                    control::crd::UserSpec {
                        clearance: vec!["top secret".to_owned()],
                    },
                ),
            )
            .await,
    );
    assert_eq!(code, 422);
    assert!(message.contains("spec.clearance[0]"), "{message}");

    let bob = cluster.create(&user("bob", &["finance"])).await;
    let session = cluster
        .create(&common::session("key-b", &bob, &["finance"]))
        .await;
    for change in [
        json!({"spec": {"label": ["finance", "legal"]}}),
        json!({"spec": {"expiresAt": "2099-01-01T00:00:00Z"}}),
    ] {
        let (code, message) = refusal(
            cluster
                .api::<Session>()
                .patch(
                    &session.name_any(),
                    &PatchParams::default(),
                    &Patch::Merge(change),
                )
                .await,
        );
        assert_eq!(code, 422);
        assert!(message.contains("a session never changes"), "{message}");
    }

    cluster
        .create(&deployment(DEPLOYMENT, &cluster.node, &["finance"]))
        .await;
    for change in [
        json!({"spec": {"node": "elsewhere"}}),
        json!({"spec": {"model": "another"}}),
        json!({"spec": {"trustedFor": ["finance", "legal"]}}),
        json!({"spec": {"trustedFor": []}}),
        json!({"spec": {"engineService": {"name": "elsewhere"}}}),
        json!({"spec": {"engineService": null}}),
        json!({"spec": {"slots": 2}}),
    ] {
        let (code, message) = refusal(
            cluster
                .api::<ModelDeployment>()
                .patch(DEPLOYMENT, &PatchParams::default(), &Patch::Merge(&change))
                .await,
        );
        assert_eq!(code, 422, "{change}");
        assert!(
            message.contains("a ModelDeployment never changes"),
            "{change}: {message}"
        );
    }
    let mut unbounded = deployment("engine-unbounded", &cluster.node, &[]);
    unbounded.spec.slots = Some(257);
    unbounded.metadata.namespace = Some(cluster.namespace.clone());
    let (code, message) = refusal(
        cluster
            .api::<ModelDeployment>()
            .create(&PostParams::default(), &unbounded)
            .await,
    );
    assert_eq!(code, 422, "{message}");
    assert!(message.contains("spec.slots"), "{message}");

    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn a_tool_from_before_its_tools_field_takes_them_at_its_next_upgrade() {
    let cluster = Cluster::connect().await;
    // The Tool definition under a group of this test's own, so changing it reaches no other test.
    let group = format!("{}.l8s-test.lemonade-server.ai", cluster.namespace);
    let mut current = serde_json::to_value(
        crd::definitions()
            .into_iter()
            .find(|d| d.spec.names.kind == "Tool")
            .unwrap(),
    )
    .unwrap();
    current["metadata"] = json!({"name": format!("tools.{group}")});
    current["spec"]["group"] = json!(group);
    // A Tool as v0.1.0 made it: no tools, nor the rules that read them.
    let mut before = current.clone();
    let spec =
        &mut before["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
    spec["required"] = json!(["server", "capabilities", "approvedFor", "isolation"]);
    let rules = spec["x-kubernetes-validations"].as_array().unwrap().clone();
    spec["x-kubernetes-validations"] = rules
        .into_iter()
        .filter(|rule| !rule["rule"].as_str().unwrap().contains("tools"))
        .chain([json!({"rule": "self.server == oldSelf.server && self.capabilities == oldSelf.capabilities && self.approvedFor == oldSelf.approvedFor && self.isolation == oldSelf.isolation"})])
        .collect();
    let crds = Api::<CustomResourceDefinition>::all(cluster.client.clone());
    let name = format!("tools.{group}");
    let resource = ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk(&group, "v1alpha1", "Tool"),
        "tools",
    );
    let tools = Api::<DynamicObject>::namespaced_with(
        cluster.client.clone(),
        &cluster.namespace,
        &resource,
    );
    for (i, definition) in [before, current].into_iter().enumerate() {
        let definition: CustomResourceDefinition = serde_json::from_value(definition).unwrap();
        crds.patch(
            &name,
            &PatchParams::apply("l8s-control-test").force(),
            &Patch::Apply(definition),
        )
        .await
        .unwrap();
        tokio::time::timeout(
            SYNC_TIMEOUT,
            await_condition(crds.clone(), &name, conditions::is_crd_established()),
        )
        .await
        .unwrap_or_else(|_| panic!("{name} not established"))
        .unwrap();
        if i == 0 {
            let old = json!({
                "apiVersion": format!("{group}/v1alpha1"),
                "kind": "Tool",
                "metadata": {"name": "docs"},
                "spec": {
                    "server": {"service": {"name": "docs"}, "port": 8080},
                    "capabilities": {"internet": true},
                    "approvedFor": [],
                    "isolation": "perCall",
                },
            });
            let created = tools
                .create(
                    &PostParams::default(),
                    &serde_json::from_value(old).unwrap(),
                )
                .await
                .unwrap();
            // Until then, control reads it as approving no tool, rather than failing every Tool's watch.
            let spec: crd::ToolSpec = serde_json::from_value(created.data["spec"].clone()).unwrap();
            assert!(
                spec.tools.is_empty() && spec.input_schemas.is_empty(),
                "{spec:?}"
            );
        }
    }
    // Helm's upgrade gives the Tool its tools; their names never change after.
    let named = |tool: &str| {
        json!({"spec": {
            "tools": [tool],
            "descriptions": {tool: "Fetches a page."},
            "inputSchemas": {tool: {"type": "object"}},
        }})
    };
    tools
        .patch(
            "docs",
            &PatchParams::default(),
            &Patch::Merge(named("fetch")),
        )
        .await
        .unwrap();
    let (code, message) = refusal(
        tools
            .patch("docs", &PatchParams::default(), &Patch::Merge(named("run")))
            .await,
    );
    assert_eq!(code, 422);
    assert!(message.contains("create a new Tool"), "{message}");

    crds.delete(&name, &DeleteParams::default()).await.unwrap();
    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn the_api_server_enforces_the_model_rules() {
    let cluster = Cluster::connect().await;
    let models = cluster.api::<Model>();
    // As written, without a typed Model's serde in between.
    let raw: Api<DynamicObject> = Api::namespaced_with(
        cluster.client.clone(),
        &cluster.namespace,
        &ApiResource::erase::<Model>(&()),
    );

    let checkpoint = |file: &str, sha256: &str| json!({"checkpoint": "unsloth/Qwen3-0.6B-GGUF:Q4_0", "files": {file: sha256}});
    let pinned = "ab".repeat(32);
    for (checkpoints, refused) in [
        (
            json!({"main": checkpoint("Qwen3-0.6B-Q4_0.gguf", "latest")}),
            "should match",
        ),
        (
            json!({"main": checkpoint("../secrets.gguf", &pinned)}),
            "no part of it is . or starts with ..",
        ),
        (
            json!({"main": {"checkpoint": "unsloth/Qwen3-0.6B-GGUF:Q4_0", "files": {}}}),
            "files",
        ),
        (
            json!({"mmproj": checkpoint("mmproj.gguf", &pinned)}),
            "every model has a main checkpoint",
        ),
        (
            json!({"main": checkpoint("a.gguf", &pinned), "Main-2": checkpoint("b.gguf", &pinned)}),
            "a role is lowercase letters",
        ),
    ] {
        let object = json!({
            "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
            "kind": "Model",
            "metadata": {"name": "refused"},
            "spec": {"name": MODEL, "recipe": "llamacpp", "checkpoints": checkpoints,
                     "approvedFor": []},
        });
        let (code, message) = refusal(
            raw.create(
                &PostParams::default(),
                &serde_json::from_value(object).unwrap(),
            )
            .await,
        );
        assert_eq!(code, 422, "{message}");
        assert!(message.contains(refused), "{refused}: {message}");
    }
    let unpinned = json!({
        "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
        "kind": "Model",
        "metadata": {"name": "unpinned"},
        "spec": {"name": "Qwen3-0.6B-vLLM", "recipe": "vllm", "approvedFor": [],
                 "checkpoints": {"main": {"checkpoint": "Qwen/Qwen3-0.6B"}}},
    });
    let created = models
        .create(
            &PostParams::default(),
            &serde_json::from_value(unpinned).unwrap(),
        )
        .await
        .unwrap();
    assert!(created.spec.checkpoints["main"].files.is_empty());

    let created = cluster.create(&model("qwen3", MODEL, &["finance"])).await;
    assert_eq!(created.spec.source, "huggingface");
    for change in [
        json!({"spec": {"source": "modelscope"}}),
        json!({"spec": {"checkpoints": {"main": checkpoint("Qwen3-0.6B-Q4_0.gguf", &"cd".repeat(32))}}}),
        json!({"spec": {"approvedFor": ["finance", "legal"]}}),
        json!({"spec": {"approvedFor": []}}),
    ] {
        let (code, message) = refusal(
            models
                .patch("qwen3", &PatchParams::default(), &Patch::Merge(&change))
                .await,
        );
        assert_eq!(code, 422, "{change}");
        assert!(message.contains("immutable"), "{change}: {message}");
    }
    let changed = models
        .patch(
            "qwen3",
            &PatchParams::default(),
            &Patch::Merge(json!({"spec": {
                "recipe": "llamacpp-hrx",
                "labels": ["vision"],
                "recipeOptions": {"ctx_size": 8192, "llamacpp_args": "--no-mmap"},
            }})),
        )
        .await
        .unwrap();
    assert_eq!(
        changed.spec.recipe_options.map(Value::Object),
        Some(json!({"ctx_size": 8192, "llamacpp_args": "--no-mmap"})),
        "Lemonade's options pass through untouched"
    );

    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn the_api_server_enforces_a_replica_model_s_rules() {
    let cluster = Cluster::connect().await;
    let models = cluster.api::<Model>();
    let raw: Api<DynamicObject> = Api::namespaced_with(
        cluster.client.clone(),
        &cluster.namespace,
        &ApiResource::erase::<Model>(&()),
    );
    let pinned = "ab".repeat(32);
    let checkpoint = |file: &str, sha256: &str| json!({"checkpoint": "unsloth/Qwen3-0.6B-GGUF:Q4_0", "files": {file: sha256}});
    for (engine, routes, refused) in [
        (
            "replica",
            None,
            "a replica model lists the routes its engines serve",
        ),
        (
            "lemonade",
            Some(json!(["/v1/chat/completions"])),
            "only a replica model does",
        ),
        (
            "replica",
            Some(json!(["/v1/completions"])),
            "Unsupported value",
        ),
        ("replica", Some(json!([])), "spec.routes"),
    ] {
        let mut spec = json!({"name": "Qwen3-0.6B-Replica", "recipe": "llama-server", "engine": engine,
                              "approvedFor": [], "checkpoints": {"main": checkpoint("Qwen3-0.6B-Q4_0.gguf", &pinned)}});
        if let Some(routes) = routes {
            spec["routes"] = routes;
        }
        let object = json!({
            "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
            "kind": "Model",
            "metadata": {"name": "refused"},
            "spec": spec,
        });
        let (code, message) = refusal(
            raw.create(
                &PostParams::default(),
                &serde_json::from_value(object).unwrap(),
            )
            .await,
        );
        assert_eq!(code, 422, "{message}");
        assert!(message.contains(refused), "{refused}: {message}");
    }
    let mut replica = model("replica", "Qwen3-0.6B-Replica", &[]);
    replica.spec.engine = EngineKind::Replica;
    replica.spec.routes = Some(vec!["/v1/chat/completions".to_owned()]);
    let replica = cluster.create(&replica).await;
    assert_eq!(replica.spec.engine, EngineKind::Replica);
    let (code, message) = refusal(
        models
            .patch(
                "replica",
                &PatchParams::default(),
                &Patch::Merge(json!({"spec": {"engine": "lemonade", "routes": null}})),
            )
            .await,
    );
    assert_eq!(code, 422, "{message}");
    assert!(message.contains("immutable"), "{message}");

    let plain = cluster.create(&model("qwen3", MODEL, &[])).await;
    assert_eq!(
        plain.spec.engine,
        EngineKind::Lemonade,
        "a Model is Lemonade's unless it says"
    );
    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn tags_are_a_set_so_their_order_is_no_change_and_none_repeats() {
    let cluster = Cluster::connect().await;
    cluster
        .create(&model("qwen3", MODEL, &["legal", "finance"]))
        .await;
    cluster
        .create(&deployment(
            DEPLOYMENT,
            &cluster.node,
            &["legal", "finance"],
        ))
        .await;
    for (resource, name, field, changed) in [
        (
            ApiResource::erase::<Model>(&()),
            "qwen3",
            "approvedFor",
            "immutable",
        ),
        (
            ApiResource::erase::<ModelDeployment>(&()),
            DEPLOYMENT,
            "trustedFor",
            "a ModelDeployment never changes",
        ),
    ] {
        let api: Api<DynamicObject> =
            Api::namespaced_with(cluster.client.clone(), &cluster.namespace, &resource);
        let tags = |tags: &[&str]| Patch::Merge(json!({"spec": {field: tags}}));
        api.patch(name, &PatchParams::default(), &tags(&["finance", "legal"]))
            .await
            .unwrap();
        for (refused, because) in [
            (["finance", "hr"], changed),
            (["finance", "finance"], "Duplicate value"),
        ] {
            let (code, message) = refusal(
                api.patch(name, &PatchParams::default(), &tags(&refused))
                    .await,
            );
            assert_eq!(code, 422, "{field} {refused:?}");
            assert!(message.contains(because), "{field} {refused:?}: {message}");
        }
    }
    let (code, message) = refusal(
        cluster
            .api::<User>()
            .create(
                &PostParams::default(),
                &cluster.here(&user("dee", &["finance", "finance"])),
            )
            .await,
    );
    assert_eq!(code, 422);
    assert!(message.contains("Duplicate value"), "{message}");

    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn sessions_live_in_kubernetes_and_go_with_their_user() {
    let cluster = Cluster::connect().await;
    cluster.until_collector_tracks_sessions().await;
    let [alice, bob] = cluster.configure(true).await;
    let (control, _running) = cluster.control(cluster.config.clone()).await;

    let finance = cluster
        .session(&control, "key-a", &alice, &["finance"])
        .await;
    cluster.session(&control, "key-b", &bob, &["legal"]).await;
    assert!(
        matches!(
            denial(control.open_request(&key_hash("key-b"), None, None)),
            Denial::LabelExceedsClearance { .. }
        ),
        "a session above its person's clearance is refused, whoever made it"
    );

    cluster
        .api::<User>()
        .delete("alice", &DeleteParams::default())
        .await
        .unwrap();
    let key = String::from(key_hash("key-a"));
    let uid = finance.uid().unwrap();
    let collected = await_condition(cluster.api::<Session>(), &key, conditions::is_deleted(&uid));
    tokio::time::timeout(SYNC_TIMEOUT, collected)
        .await
        .expect("the garbage collector kept alice's session")
        .unwrap();
    let refused = until_decided(|| control.check_key(&key_hash("key-a")), Result::is_err).await;
    assert_eq!(refused.unwrap_err().code, ErrorCode::InvalidApiKey);

    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn a_watch_cut_off_lists_everything_again_once_it_reconnects() {
    let cluster = Cluster::connect().await;
    let relay = Relay::to(&cluster).await;
    let (control, _running) = cluster.control(relay.config.clone()).await;

    relay.set(Relay::CUT);
    // Made while every watch is cut off, so only one that reconnects sees them.
    let bob = cluster.create(&user("bob", &["finance"])).await;
    cluster
        .create(&common::session("key-b", &bob, &["finance"]))
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    relay.set(Relay::FORWARDING);

    until_decided(|| control.check_key(&key_hash("key-b")), Result::is_ok)
        .await
        .unwrap();
    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn a_stalled_api_server_fails_control_closed_in_time_and_a_quiet_one_never() {
    let cluster = Cluster::connect().await;
    let relay = Relay::to(&cluster).await;
    let (quiet, _quiet_running) = cluster.control(cluster.config.clone()).await;
    let (stalled, _stalled_running) = cluster.control(relay.config.clone()).await;

    // Nothing in the namespace changes from here on.
    relay.set(Relay::STALLED);
    let since = Instant::now();
    let mut closed_after = None;
    while since.elapsed() < FAIL_CLOSED_WITHIN + Duration::from_secs(5) {
        assert!(
            quiet.users().is_some(),
            "a quiet watch that works counted as failing after {:?}",
            since.elapsed()
        );
        if closed_after.is_none() && stalled.users().is_none() {
            closed_after = Some(since.elapsed());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let closed_after =
        closed_after.expect("control behind a stalled API server never failed closed");
    assert!(closed_after <= FAIL_CLOSED_WITHIN, "{closed_after:?}");

    relay.set(Relay::FORWARDING);
    let answering = Instant::now();
    while stalled.users().is_none() {
        assert!(
            answering.elapsed() < RECOVER_WITHIN,
            "control never trusted the API server again"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn a_deleted_model_deployment_takes_no_new_request_but_its_started_one_completes() {
    let cluster = Cluster::connect().await;
    let [_, bob] = cluster.configure(true).await;
    let (control, _running) = cluster.control(cluster.config.clone()).await;
    cluster.until_conditions(DEPLOYMENT, READY).await;
    cluster.session(&control, "key-b", &bob, &["finance"]).await;
    let request = started(&control, "key-b");

    cluster
        .api::<ModelDeployment>()
        .delete(DEPLOYMENT, &DeleteParams::default())
        .await
        .unwrap();

    until_decided(
        || control.open_request(&key_hash("key-b"), Some(&name(MODEL)), None),
        Result::is_err,
    )
    .await
    .unwrap_err();
    control
        .complete_request(&key_hash("key-b"), request, Answer::Held)
        .unwrap();
    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn an_expired_session_is_refused_and_swept() {
    let cluster = Cluster::connect().await;
    let [_, bob] = cluster.configure(true).await;
    let (control, _running) = cluster.control(cluster.config.clone()).await;
    cluster.until_conditions(DEPLOYMENT, READY).await;
    let mut soon = common::session("key-b", &bob, &["finance"]);
    soon.spec.expires_at = Time(Timestamp::now() + SignedDuration::from_secs(3));
    let created = cluster.create(&soon).await;
    until_decided(|| control.check_key(&key_hash("key-b")), Result::is_ok)
        .await
        .unwrap();

    let refused = until_decided(|| control.check_key(&key_hash("key-b")), Result::is_err).await;
    assert_eq!(refused.unwrap_err().code, ErrorCode::InvalidApiKey);
    assert!(Timestamp::now() >= created.spec.expires_at.0);
    let key = String::from(key_hash("key-b"));
    let uid = created.uid().unwrap();
    let swept = await_condition(cluster.api::<Session>(), &key, conditions::is_deleted(&uid));
    tokio::time::timeout(SYNC_TIMEOUT, swept)
        .await
        .expect("control never deleted the expired session")
        .unwrap();

    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn a_user_or_session_being_deleted_is_refused_at_once() {
    let cluster = Cluster::connect().await;
    let [alice, bob] = cluster.configure(true).await;
    cluster.hold::<User>("alice", true).await;
    let (control, _running) = cluster.control(cluster.config.clone()).await;
    cluster.until_conditions(DEPLOYMENT, READY).await;
    cluster
        .session(&control, "key-a", &alice, &["finance"])
        .await;
    cluster.session(&control, "key-b", &bob, &["finance"]).await;
    let alices = started(&control, "key-a");
    let bobs = started(&control, "key-b");
    let sessions = cluster.api::<Session>();

    // Held by a finalizer, alice stays, and the garbage collector leaves her session alone.
    cluster
        .api::<User>()
        .delete("alice", &DeleteParams::background())
        .await
        .unwrap();
    let refused = until_decided(|| control.check_key(&key_hash("key-a")), Result::is_err).await;
    assert_eq!(refused.unwrap_err().code, ErrorCode::InvalidApiKey);
    assert_eq!(
        denial(control.complete_request(&key_hash("key-a"), alices, Answer::Held)),
        Denial::UserRevoked
    );
    let alices_key = String::from(key_hash("key-a"));
    assert!(sessions.get_opt(&alices_key).await.unwrap().is_some());

    let bobs_key = String::from(key_hash("key-b"));
    cluster.hold::<Session>(&bobs_key, true).await;
    sessions
        .delete(&bobs_key, &DeleteParams::foreground())
        .await
        .unwrap();
    let refused = until_decided(|| control.check_key(&key_hash("key-b")), Result::is_err).await;
    assert_eq!(refused.unwrap_err().code, ErrorCode::InvalidApiKey);
    assert_eq!(
        denial(control.complete_request(&key_hash("key-b"), bobs, Answer::Held)),
        Denial::SessionClosed
    );
    assert!(sessions.get_opt(&bobs_key).await.unwrap().is_some());

    cluster.hold::<User>("alice", false).await;
    cluster.hold::<Session>(&bobs_key, false).await;
    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn an_engine_is_ready_only_while_its_pod_is_and_its_status_says_so() {
    let cluster = Cluster::connect().await;
    let (_control, _running) = cluster.control(cluster.config.clone()).await;
    let deployments = cluster.api::<ModelDeployment>();

    cluster.configure(false).await;
    cluster
        .until_conditions(
            DEPLOYMENT,
            [
                ("Accepted", "True", "Applied"),
                ("Ready", "False", "EndpointNotReady"),
            ],
        )
        .await;
    deployments
        .patch_status(
            DEPLOYMENT,
            &PatchParams::apply("another-writer"),
            &Patch::Apply(json!({
                "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
                "kind": "ModelDeployment",
                "status": {"conditions": [{
                    "type": "Scheduled", "status": "True", "reason": "Placed", "message": "",
                    "lastTransitionTime": "2026-01-01T00:00:00Z",
                }]},
            })),
        )
        .await
        .unwrap();
    cluster.set_ready(DEPLOYMENT, true).await;
    cluster.until_conditions(DEPLOYMENT, READY).await;
    let written = deployments.get(DEPLOYMENT).await.unwrap();
    let conditions = &written.status.as_ref().unwrap().conditions;
    assert!(
        conditions.iter().any(|c| c.type_ == "Scheduled"),
        "another writer's condition stays: {conditions:?}"
    );
    let accepted = conditions.iter().find(|c| c.type_ == "Accepted").unwrap();
    assert_eq!(accepted.message, "serves only sessions labeled finance");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        deployments
            .get(DEPLOYMENT)
            .await
            .unwrap()
            .resource_version(),
        written.resource_version(),
        "control doesn't rewrite a status that already says what it would"
    );
    cluster.set_ready(DEPLOYMENT, false).await;
    cluster
        .until_conditions(
            DEPLOYMENT,
            [
                ("Accepted", "True", "Applied"),
                ("Ready", "False", "EndpointNotReady"),
            ],
        )
        .await;

    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn an_engine_whose_service_has_a_slice_on_another_node_from_any_writer_is_not_ready() {
    let cluster = Cluster::connect().await;
    let (_control, _running) = cluster.control(cluster.config.clone()).await;
    cluster.configure(true).await;
    cluster.until_conditions(DEPLOYMENT, READY).await;
    // kube-proxy routes over it as over the controller's own; its endpoint's readiness is unset.
    cluster
        .create(
            &serde_json::from_value::<EndpointSlice>(json!({
                "metadata": {
                    "name": format!("{DEPLOYMENT}-elsewhere"),
                    "labels": {
                        "kubernetes.io/service-name": DEPLOYMENT,
                        "endpointslice.kubernetes.io/managed-by": "someone-else",
                    },
                },
                "addressType": "IPv4",
                "endpoints": [{"addresses": ["10.0.0.9"], "nodeName": "elsewhere"}],
                "ports": [{"port": 8080}],
            }))
            .unwrap(),
        )
        .await;
    cluster
        .until_conditions(
            DEPLOYMENT,
            [
                ("Accepted", "True", "Applied"),
                ("Ready", "False", "EndpointOnOtherNode"),
            ],
        )
        .await;

    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn control_sweeps_ended_sessions_on_its_rbac() {
    let cluster = Cluster::connect().await;
    let installed = cluster.apply(RBAC).await;
    let account = format!(
        "system:serviceaccount:{}:{CONTROL_ACCOUNT}",
        cluster.namespace
    );
    let bob = cluster.create(&user("bob", &["finance"])).await;
    let mut expired = common::session("key-b", &bob, &["finance"]);
    expired.spec.expires_at = Time(Timestamp::now() - SignedDuration::from_mins(1));
    let expired = cluster.create(&expired).await;
    let as_control = impersonating(cluster.config.clone(), &account, &[]);
    let (_control, _running) = cluster.control(as_control).await;

    cluster
        .until_gone(
            &expired,
            "control never deleted a session expired at its start",
        )
        .await;
    let mut late = common::session("key-late", &bob, &["finance"]);
    late.spec.expires_at = Time(Timestamp::now() - SignedDuration::from_mins(1));
    let late = cluster.create(&late).await;
    cluster
        .until_gone(
            &late,
            "control never deleted a session that arrived expired",
        )
        .await;

    for (api, name) in installed {
        api.delete(&name, &DeleteParams::default()).await.unwrap();
    }
    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn control_runs_on_its_rbac_alone() {
    let cluster = Cluster::connect().await;
    let installed = cluster.apply(RBAC).await;
    let account = format!(
        "system:serviceaccount:{}:{CONTROL_ACCOUNT}",
        cluster.namespace
    );
    let as_control = impersonating(cluster.config.clone(), &account, &[]);
    let [_, bob] = cluster.configure(true).await;
    let (_control, _running) = cluster.control(as_control.clone()).await;
    let as_control = Client::try_from(as_control).unwrap();

    let mut orphan = deployment("engine-orphan", &cluster.node, &["finance"]);
    orphan.spec.model = "missing".to_owned();
    cluster.create(&orphan).await;
    cluster
        .create(&model("qwen3-copy", MODEL, &["finance"]))
        .await;
    let mut copy = deployment("engine-copy", &cluster.node, &["finance"]);
    copy.spec.model = "qwen3-copy".to_owned();
    cluster.create(&copy).await;
    cluster.until_conditions(DEPLOYMENT, READY).await;
    cluster
        .until_conditions(
            "engine-orphan",
            [
                ("Accepted", "False", "ModelNotFound"),
                ("Ready", "False", "NotAdmitted"),
            ],
        )
        .await;
    cluster
        .until_conditions(
            "engine-copy",
            [
                ("Accepted", "False", "DuplicateModelName"),
                ("Ready", "False", "NotAdmitted"),
            ],
        )
        .await;

    let forbidden = [
        refusal(
            Api::<Session>::namespaced(as_control.clone(), &cluster.namespace)
                .create(
                    &PostParams::default(),
                    &cluster.here(&common::session("key-c", &bob, &["finance"])),
                )
                .await,
        ),
        refusal(
            Api::<Secret>::namespaced(as_control.clone(), &cluster.namespace)
                .list(&ListParams::default())
                .await,
        ),
        refusal(
            Api::<Pod>::all(as_control.clone())
                .list(&ListParams::default())
                .await,
        ),
        refusal(
            Api::<EndpointSlice>::all(as_control.clone())
                .list(&ListParams::default())
                .await,
        ),
        refusal(
            Api::<User>::namespaced(as_control.clone(), &cluster.namespace)
                .patch(
                    "bob",
                    &PatchParams::default(),
                    &Patch::Merge(json!({"spec": {"clearance": ["finance", "legal"]}})),
                )
                .await,
        ),
        refusal(
            Api::<ConfigMap>::namespaced(as_control, &cluster.namespace)
                .get("kube-root-ca.crt")
                .await,
        ),
    ];
    assert!(
        forbidden.iter().all(|(code, _)| *code == 403),
        "{forbidden:?}"
    );

    for (api, name) in installed {
        api.delete(&name, &DeleteParams::default()).await.unwrap();
    }
    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn the_api_server_enforces_the_tool_rules() {
    let cluster = Cluster::connect().await;
    let raw: Api<DynamicObject> = Api::namespaced_with(
        cluster.client.clone(),
        &cluster.namespace,
        &ApiResource::erase::<Tool>(&()),
    );
    let tool = |name: &str, spec: Value| {
        serde_json::from_value::<DynamicObject>(json!({
            "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
            "kind": "Tool",
            "metadata": {"name": name},
            "spec": spec,
        }))
        .unwrap()
    };
    let spec = json!({
        "server": {"service": {"name": "runner"}, "port": 8080},
        "capabilities": {"internet": false},
        "approvedFor": ["finance"],
        "isolation": "perCall",
        "tools": ["run"],
        "descriptions": {"run": "Runs code."},
        "inputSchemas": {"run": {"type": "object", "properties": {"code": {"type": "string"}}, "required": ["code"]}},
    });
    let mut unnamed = spec.clone();
    unnamed.as_object_mut().unwrap().remove("tools");
    let mut none = spec.clone();
    none["tools"] = json!([]);
    let mut undescribed = spec.clone();
    undescribed["descriptions"] = json!({"list": "Lists notes."});
    let mut unschemed = spec.clone();
    unschemed["inputSchemas"] = json!({"list": {"type": "object"}});
    let mut odd_tool = spec.clone();
    odd_tool["tools"] = json!(["run code"]);
    let mut unstated = spec.clone();
    unstated["capabilities"] = json!({});
    let mut shared = spec.clone();
    shared["isolation"] = json!("shared");
    let mut odd_name = spec.clone();
    odd_name["descriptions"] = json!({"run code": "Runs code."});
    let mut long = spec.clone();
    long["descriptions"] = json!({"run": "x".repeat(4097)});
    let mut many = spec.clone();
    many["descriptions"] = json!({"run": "x".repeat(4096), "list": "x".repeat(4096), "stop": "x"});
    for (name, spec, refused) in [
        ("code_runner", spec.clone(), "DNS label"),
        ("runner", unnamed, "tools"),
        ("runner", none, "should have at least 1 items"),
        ("runner", odd_tool, "should match"),
        ("runner", undescribed, "descriptions needs one"),
        ("runner", unschemed, "inputSchemas needs one"),
        ("runner", unstated, "internet"),
        ("runner", shared, "isolation"),
        ("runner", odd_name, "a tool's name is letters"),
        ("runner", long, "4096"),
        ("runner", many, "8,192 characters together"),
    ] {
        let (code, message) = refusal(raw.create(&PostParams::default(), &tool(name, spec)).await);
        assert_eq!(code, 422, "{message}");
        assert!(message.contains(refused), "{refused}: {message}");
    }

    let created = raw
        .create(&PostParams::default(), &tool("runner", spec))
        .await
        .unwrap();
    assert_eq!(created.data["spec"]["server"]["path"], "/mcp");
    let tools = cluster.api::<Tool>();
    for change in [
        json!({"spec": {"approvedFor": ["finance", "legal"]}}),
        json!({"spec": {"capabilities": {"internet": true}}}),
        json!({"spec": {"server": {"port": 9090}}}),
        json!({"spec": {"isolation": "perLabel"}}),
        json!({"spec": {"tools": ["run", "export"]}}),
    ] {
        let (code, message) = refusal(
            tools
                .patch("runner", &PatchParams::default(), &Patch::Merge(&change))
                .await,
        );
        assert_eq!(code, 422, "{change}");
        assert!(
            message.contains("only descriptions and inputSchemas change"),
            "{change}: {message}"
        );
    }
    for change in [
        json!({"spec": {"descriptions": {"run": "Runs Python."}}}),
        json!({"spec": {"inputSchemas": {"run": {"type": "object", "properties": {"code": {"type": "string", "description": "A Python program."}}}}}}),
    ] {
        tools
            .patch("runner", &PatchParams::default(), &Patch::Merge(&change))
            .await
            .unwrap();
    }
    let stored = tools.get("runner").await.unwrap();
    assert_eq!(
        stored.spec.input_schemas["run"]["properties"]["code"]["description"],
        "A Python program."
    );

    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn control_judges_tools_and_configures_agentgateway_on_its_rbac() {
    let cluster = Cluster::connect().await;
    let installed = cluster.apply(RBAC).await;
    let account = format!(
        "system:serviceaccount:{}:{CONTROL_ACCOUNT}",
        cluster.namespace
    );
    cluster
        .api::<ConfigMap>()
        .create(
            &PostParams::default(),
            &serde_json::from_value(json!({"metadata": {"name": "l8s-agentgateway"}})).unwrap(),
        )
        .await
        .unwrap();
    let tool = |name: &str, isolation: &str| -> Tool {
        serde_json::from_value(json!({
            "metadata": {"name": name},
            "spec": {
                "server": {"service": {"name": name}, "port": 8080},
                "capabilities": {"internet": false},
                "approvedFor": ["finance"],
                "isolation": isolation,
                "tools": ["run"],
                "descriptions": {"run": "Runs code."},
                "inputSchemas": {"run": {"type": "object", "properties": {"code": {"type": "string"}}, "required": ["code"]}},
            },
        }))
        .unwrap()
    };
    cluster.create(&tool("runner", "perCall")).await;
    cluster.create(&tool("docs", "perLabel")).await;
    let (control, _running) = Control::start(
        impersonating(cluster.config.clone(), &account, &[]),
        &cluster.namespace,
        DEFAULT_MAX_SESSION_LIFETIME,
        Some(Agentgateway {
            config_map: "l8s-agentgateway".to_owned(),
            cluster_domain: "cluster.local".to_owned(),
        }),
    )
    .unwrap();
    tokio::time::timeout(SYNC_TIMEOUT, control.synced())
        .await
        .expect("control's caches never synced");

    cluster
        .until_tool_conditions(
            "runner",
            [
                ("Accepted", "True", "Applied"),
                ("Ready", "False", "NoEndpointSlices"),
            ],
        )
        .await;
    cluster
        .until_tool_conditions(
            "docs",
            [
                ("Accepted", "False", "PerLabelNotBuilt"),
                ("Ready", "False", "NotAdmitted"),
            ],
        )
        .await;
    let host = format!(
        "http://runner.{}.svc.cluster.local.:8080/mcp",
        cluster.namespace
    );
    cluster
        .until_tools_configured(json!([[{"name": "runner", "mcp": {"host": host}}]]))
        .await;

    cluster
        .api::<Tool>()
        .delete("runner", &DeleteParams::default())
        .await
        .unwrap();
    cluster.until_tools_configured(json!([])).await;

    for (api, name) in installed {
        api.delete(&name, &DeleteParams::default()).await.unwrap();
    }
    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn only_operators_create_sessions_each_with_one_user_owner() {
    let cluster = Cluster::connect().await;
    let mut installed = cluster.apply(RBAC).await;
    installed.extend(cluster.apply(ADMISSION).await);
    let account = format!(
        "system:serviceaccount:{}:{CONTROL_ACCOUNT}",
        cluster.namespace
    );
    let as_control = impersonating(cluster.config.clone(), &account, &[]);
    let operator = Client::try_from(impersonating(
        cluster.config.clone(),
        "olivia",
        &[OPERATORS],
    ))
    .unwrap();
    let outsider = impersonating(cluster.config.clone(), "oscar", &[]);
    cluster
        .create(
            &serde_json::from_value::<Role>(json!({
                "metadata": {"name": "session-writer"},
                "rules": [{"apiGroups": ["l8s.lemonade-server.ai"], "resources": ["sessions"], "verbs": ["create"]}],
            }))
            .unwrap(),
        )
        .await;
    cluster
        .create(
            &serde_json::from_value::<RoleBinding>(json!({
                "metadata": {"name": "session-writer"},
                "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": "session-writer"},
                "subjects": [
                    {"apiGroup": "rbac.authorization.k8s.io", "kind": "User", "name": "oscar"},
                    {"kind": "ServiceAccount", "name": CONTROL_ACCOUNT, "namespace": cluster.namespace},
                ],
            }))
            .unwrap(),
        )
        .await;
    let alice = cluster.create(&user("alice", &["finance", "legal"])).await;
    let bob = cluster.create(&user("bob", &["finance"])).await;
    let (control, _running) = cluster.control(as_control.clone()).await;

    for (who, refused) in [("oscar", outsider), ("control", as_control)] {
        let (code, message) = cluster.until_admission_refuses(refused, &bob).await;
        assert_eq!(code, 403, "{who}");
        assert!(
            message.contains("only l8s:operators create sessions"),
            "{who}: {message}"
        );
    }

    let as_operator = Api::<Session>::namespaced(operator, &cluster.namespace);
    as_operator
        .create(
            &PostParams::default(),
            &cluster.here(&common::session("key-o", &bob, &["finance"])),
        )
        .await
        .unwrap();
    until_decided(|| control.check_key(&key_hash("key-o")), Result::is_ok)
        .await
        .unwrap();
    let maximum = SignedDuration::try_from(DEFAULT_MAX_SESSION_LIFETIME).unwrap();
    let mut over = cluster.here(&common::session("key-over", &bob, &["finance"]));
    over.spec.expires_at = Time(Timestamp::now() + maximum + SignedDuration::from_hours(24));
    as_operator
        .create(&PostParams::default(), &over)
        .await
        .unwrap();
    let refused = until_decided(
        || control.check_key(&key_hash("key-over")),
        |r| r.as_ref().is_err_and(|e| e.denial.is_some()),
    )
    .await;
    assert!(matches!(
        denial(refused),
        Denial::ExpiryBeyondMaximum { .. }
    ));

    let mut two_owners = cluster.here(&common::session("key-two", &bob, &["finance"]));
    two_owners
        .metadata
        .owner_references
        .as_mut()
        .unwrap()
        .extend(alice.owner_ref(&()));
    let mut not_a_user = cluster.here(&common::session("key-model", &bob, &["finance"]));
    not_a_user.metadata.owner_references.as_mut().unwrap()[0].kind = "Model".to_owned();
    for wrong_owners in [two_owners, not_a_user] {
        let (code, message) = refusal(
            as_operator
                .create(&PostParams::default(), &wrong_owners)
                .await,
        );
        assert_eq!(code, 403);
        assert!(message.contains("exactly one owner"), "{message}");
    }

    for (api, name) in installed {
        api.delete(&name, &DeleteParams::default()).await.unwrap();
    }
    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn a_sessions_owner_never_changes_though_it_can_be_removed() {
    let cluster = Cluster::connect().await;
    cluster.until_collector_tracks_sessions().await;
    let mut installed = cluster.apply(RBAC).await;
    installed.extend(cluster.apply(ADMISSION).await);
    let account = format!(
        "system:serviceaccount:{}:{CONTROL_ACCOUNT}",
        cluster.namespace
    );
    let as_control = impersonating(cluster.config.clone(), &account, &[]);
    let operator = Client::try_from(impersonating(
        cluster.config.clone(),
        "olivia",
        &[OPERATORS],
    ))
    .unwrap();
    let alice = cluster.create(&user("alice", &["finance", "legal"])).await;
    let bob = cluster.create(&user("bob", &["finance"])).await;
    let (control, _running) = cluster.control(as_control).await;
    cluster
        .until_admission_refuses(cluster.config.clone(), &bob)
        .await;
    Api::<Session>::namespaced(operator, &cluster.namespace)
        .create(
            &PostParams::default(),
            &cluster.here(&common::session("key-b", &bob, &["finance"])),
        )
        .await
        .unwrap();
    until_decided(|| control.check_key(&key_hash("key-b")), Result::is_ok)
        .await
        .unwrap();
    let bobs_key = String::from(key_hash("key-b"));
    let (code, message) = refusal(
        cluster
            .api::<Session>()
            .patch(
                &bobs_key,
                &PatchParams::default(),
                &Patch::Merge(json!({"metadata": {"ownerReferences": [
                    bob.owner_ref(&()), alice.owner_ref(&()),
                ]}})),
            )
            .await,
    );
    assert_eq!(code, 403);
    assert!(message.contains("owner never changes"), "{message}");
    cluster
        .api::<User>()
        .delete("bob", &DeleteParams::orphan())
        .await
        .unwrap();
    let orphaned = await_condition(
        cluster.api::<Session>(),
        &bobs_key,
        |s: Option<&Session>| s.is_some_and(|s| s.owner_references().is_empty()),
    );
    tokio::time::timeout(SYNC_TIMEOUT, orphaned)
        .await
        .expect("the garbage collector never orphaned bob's session")
        .unwrap();
    let orphaned = until_decided(|| control.check_key(&key_hash("key-b")), Result::is_err).await;
    assert_eq!(orphaned.unwrap_err().code, ErrorCode::InvalidApiKey);

    for (api, name) in installed {
        api.delete(&name, &DeleteParams::default()).await.unwrap();
    }
    cluster.delete_namespace().await;
}

/// Lemonade's `ConfigMap`, asking for 640 MiB, and two pause pods mounting it: Lemonade's, as the
/// chart labels it, and another, once `admission.json` refuses control's writes to the other.
/// Returns the `ConfigMap`, Lemonade's pod, and control's account.
async fn lemonade_pods(cluster: &Cluster) -> (ConfigMap, Pod, String) {
    let labels = json!({"app.kubernetes.io/name": "l8s", "app.kubernetes.io/instance": "l8s",
                        "app.kubernetes.io/component": "lemonade"});
    let config_map = cluster
        .create(
            &serde_json::from_value::<ConfigMap>(json!({
                "metadata": {"name": "lemonade-defaults", "labels": labels,
                             "annotations": {"l8s.lemonade-server.ai/memory-mib": "640"}},
                "data": {"engines.txt": "one\n"},
            }))
            .unwrap(),
        )
        .await;
    let paused = |name: &str, labels: &Value| {
        serde_json::from_value::<Pod>(json!({
            "metadata": {"name": name, "labels": labels},
            "spec": {
                "nodeName": cluster.node,
                "containers": [{
                    "name": "lemonade",
                    // Every kind node holds its sandbox image, so nothing is pulled.
                    "image": "registry.k8s.io/pause:3.10",
                    "imagePullPolicy": "IfNotPresent",
                    "resources": {"requests": {"cpu": "10m", "memory": "512Mi"}},
                    // As the chart names Lemonade's port, by which control finds its pods.
                    "ports": [{"name": "http", "containerPort": 13305}],
                }],
                "volumes": [{"name": "defaults", "configMap": {"name": "lemonade-defaults"}}],
            },
        }))
        .unwrap()
    };
    let pod = cluster.create(&paused("lemonade", &labels)).await;
    cluster
        .create(&paused(
            "other",
            &json!({"app.kubernetes.io/name": "other"}),
        ))
        .await;
    let account = format!(
        "system:serviceaccount:{}:{CONTROL_ACCOUNT}",
        cluster.namespace
    );
    let as_control = Api::<Pod>::namespaced(
        Client::try_from(impersonating(cluster.config.clone(), &account, &[])).unwrap(),
        &cluster.namespace,
    );
    let deadline = Instant::now() + SYNC_TIMEOUT;
    while !refused(
        as_control
            .patch("other", &PatchParams::default(), &told())
            .await,
    ) {
        assert!(
            Instant::now() < deadline,
            "the admission policy never took effect"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    (config_map, pod, account)
}

/// Whether the admission policy refused a write.
fn refused(patched: Result<Pod, kube::Error>) -> bool {
    match patched {
        Err(kube::Error::Api(status)) => {
            status.code == 403 && status.message.contains("ValidatingAdmissionPolicy")
        }
        _ => false,
    }
}

/// Control's write of a `ConfigMap`'s version on a pod.
fn told() -> Patch<Value> {
    Patch::Merge(json!({"metadata": {"annotations": {
        "l8s.lemonade-server.ai/defaults": "1",
        "l8s.lemonade-server.ai/memory-allocated": "640",
    }}}))
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn control_writes_only_its_annotation_and_memory_request_and_only_to_lemonades_pods() {
    let cluster = Cluster::connect().await;
    let mut installed = cluster.apply(RBAC).await;
    installed.extend(cluster.apply(ADMISSION).await);
    let (_, _, account) = lemonade_pods(&cluster).await;
    let as_control = Api::<Pod>::namespaced(
        Client::try_from(impersonating(cluster.config.clone(), &account, &[])).unwrap(),
        &cluster.namespace,
    );
    let resized = Patch::Strategic(json!({"spec": {"containers": [
        {"name": "lemonade", "resources": {"requests": {"memory": "1Gi"}}},
    ]}}));
    assert!(refused(
        as_control
            .patch_subresource("resize", "other", &PatchParams::default(), &resized)
            .await
    ));
    let cpu = Patch::Strategic(json!({"spec": {"containers": [
        {"name": "lemonade", "resources": {"requests": {"cpu": "20m"}}},
    ]}}));
    assert!(refused(
        as_control
            .patch_subresource("resize", "lemonade", &PatchParams::default(), &cpu)
            .await
    ));
    // Below the request the chart renders, which would make Lemonade's pod the first a node short of memory evicts.
    let starved = Patch::Strategic(json!({"spec": {"containers": [
        {"name": "lemonade", "resources": {"requests": {"memory": "256Mi"}}},
    ]}}));
    assert!(refused(
        as_control
            .patch_subresource("resize", "lemonade", &PatchParams::default(), &starved)
            .await
    ));
    for change in [
        json!({"metadata": {"labels": {"app.kubernetes.io/component": "gateway"}}}),
        json!({"metadata": {"annotations": {"other": "1"}}}),
        json!({"spec": {"activeDeadlineSeconds": 60}}),
    ] {
        assert!(
            refused(
                as_control
                    .patch("lemonade", &PatchParams::default(), &Patch::Merge(&change))
                    .await
            ),
            "control may write {change} to Lemonade's pod"
        );
    }
    as_control
        .patch("lemonade", &PatchParams::default(), &told())
        .await
        .unwrap();
    as_control
        .patch_subresource("resize", "lemonade", &PatchParams::default(), &resized)
        .await
        .unwrap();

    for (api, name) in installed {
        api.delete(&name, &DeleteParams::default()).await.unwrap();
    }
    cluster.delete_namespace().await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn control_tells_lemonades_pod_of_its_config_map_and_memory_and_resizes_it_in_place() {
    let cluster = Cluster::connect().await;
    let mut installed = cluster.apply(RBAC).await;
    installed.extend(cluster.apply(ADMISSION).await);
    let (config_map, pod, account) = lemonade_pods(&cluster).await;
    let (_control, _running) = cluster
        .control(impersonating(cluster.config.clone(), &account, &[]))
        .await;

    let until = |version: String, memory: &'static str, mib: &'static str| {
        await_condition(cluster.api::<Pod>(), "lemonade", move |p: Option<&Pod>| {
            p.is_some_and(|p| {
                let requested = p.spec.as_ref().and_then(|s| {
                    s.containers[0]
                        .resources
                        .as_ref()?
                        .requests
                        .as_ref()?
                        .get("memory")
                        .cloned()
                });
                // The kubelet's own report of the resize, which the registrar waits for.
                let allocated = p
                    .status
                    .as_ref()
                    .and_then(|s| s.container_statuses.as_ref()?.first()?.resources.as_ref())
                    .and_then(|r| r.requests.as_ref()?.get("memory").cloned());
                p.annotations().get("l8s.lemonade-server.ai/defaults") == Some(&version)
                    && requested.is_some_and(|q| q.0 == memory)
                    && allocated.is_some_and(|q| q.0 == memory)
                    && p.annotations()
                        .get("l8s.lemonade-server.ai/memory-allocated")
                        == Some(&mib.to_owned())
            })
        })
    };
    tokio::time::timeout(
        SYNC_TIMEOUT,
        until(config_map.resource_version().unwrap(), "640Mi", "640"),
    )
    .await
    .expect("control never told the pod of its ConfigMap or its memory, or resized it")
    .unwrap();
    assert_eq!(
        pod.uid(),
        cluster.api::<Pod>().get("lemonade").await.unwrap().uid()
    );

    let changed = cluster
        .api::<ConfigMap>()
        .patch(
            "lemonade-defaults",
            &PatchParams::default(),
            &Patch::Merge(json!({
                "metadata": {"annotations": {"l8s.lemonade-server.ai/memory-mib": "2048"}},
                "data": {"engines.txt": "one\ntwo\n"},
            })),
        )
        .await
        .unwrap();
    tokio::time::timeout(
        SYNC_TIMEOUT,
        until(changed.resource_version().unwrap(), "2Gi", "2048"),
    )
    .await
    .expect(
        "control never told the pod of its ConfigMap's change or its memory, or resized it again",
    )
    .unwrap();
    assert_eq!(
        pod.uid(),
        cluster.api::<Pod>().get("lemonade").await.unwrap().uid()
    );

    for (api, name) in installed {
        api.delete(&name, &DeleteParams::default()).await.unwrap();
    }
    cluster.delete_namespace().await;
}

/// Control as `account`, started while it can't read Nodes, which it can 3 s later, as a busy API server lists them
/// last; returned once its caches have synced.
async fn control_reading_nodes_late(cluster: &Cluster, account: &str) -> (Control, JoinSet<()>) {
    let bindings = Api::<ClusterRoleBinding>::all(cluster.client.clone());
    let reads_nodes = bindings
        .list(&ListParams::default())
        .await
        .unwrap()
        .items
        .into_iter()
        .find(|b| {
            b.subjects.iter().flatten().any(|s| {
                s.name == CONTROL_ACCOUNT && s.namespace.as_deref() == Some(&cluster.namespace)
            })
        })
        .unwrap();
    bindings
        .delete(&reads_nodes.name_any(), &DeleteParams::default())
        .await
        .unwrap();
    let (control, running) = Control::start(
        impersonating(cluster.config.clone(), account, &[]),
        &cluster.namespace,
        DEFAULT_MAX_SESSION_LIFETIME,
        None,
    )
    .unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    bindings
        .create(
            &PostParams::default(),
            &ClusterRoleBinding {
                metadata: ObjectMeta {
                    name: reads_nodes.metadata.name.clone(),
                    labels: reads_nodes.metadata.labels.clone(),
                    ..ObjectMeta::default()
                },
                ..reads_nodes
            },
        )
        .await
        .unwrap();
    tokio::time::timeout(SYNC_TIMEOUT, control.synced())
        .await
        .expect("control's caches never synced");
    (control, running)
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn control_asks_once_for_a_resize_past_the_nodes_memory_until_the_need_changes() {
    let (captured, _guard) = Captured::install();
    let refusals = || {
        captured
            .text()
            .lines()
            .filter(|line| line.contains("Kubernetes refused to resize"))
            .count()
    };
    let cluster = Cluster::connect().await;
    let mut installed = cluster.apply(RBAC).await;
    installed.extend(cluster.apply(ADMISSION).await);
    let (_, _, account) = lemonade_pods(&cluster).await;
    let budget = |mib: &str| {
        Patch::Merge(json!({
            "metadata": {"annotations": {"l8s.lemonade-server.ai/memory-mib": mib}},
        }))
    };
    // 1 TiB, past any test node's allocatable memory.
    cluster
        .api::<ConfigMap>()
        .patch(
            "lemonade-defaults",
            &PatchParams::default(),
            &budget("1048576"),
        )
        .await
        .unwrap();
    // The Node cache lists last, as on a busy API server: control reads no Node until its binding is back, while the
    // pod, with its address, and the ConfigMap are already there to step through.
    tokio::time::timeout(
        SYNC_TIMEOUT,
        await_condition(cluster.api::<Pod>(), "lemonade", |p: Option<&Pod>| {
            p.and_then(|p| p.status.as_ref()?.pod_ip.as_ref()).is_some()
        }),
    )
    .await
    .expect("the pod never got an address")
    .unwrap();
    let (control, _running) = control_reading_nodes_late(&cluster, &account).await;
    let address = tokio::time::timeout(SYNC_TIMEOUT, async {
        loop {
            let pod = cluster.api::<Pod>().get("lemonade").await.unwrap();
            if let Some(address) = pod.status.and_then(|s| s.pod_ip)
                && !control.may_resize(&address, &cluster.node, 1_048_576)
            {
                return address;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("control never recorded the API server's refusal");

    // Another change to the ConfigMap, of the same budget, which control tells the pod of.
    let changed = cluster
        .api::<ConfigMap>()
        .patch(
            "lemonade-defaults",
            &PatchParams::default(),
            &Patch::Merge(json!({"data": {"other.txt": "1"}})),
        )
        .await
        .unwrap();
    tokio::time::timeout(
        SYNC_TIMEOUT,
        await_condition(cluster.api::<Pod>(), "lemonade", move |p: Option<&Pod>| {
            p.is_some_and(|p| {
                p.annotations().get("l8s.lemonade-server.ai/defaults")
                    == changed.resource_version().as_ref()
            })
        }),
    )
    .await
    .expect("control never told the pod of its ConfigMap's change")
    .unwrap();
    // The pod event of that write, which control steps through too.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(refusals(), 1, "control asked again for the same resize");
    assert!(!control.may_resize(&address, &cluster.node, 1_048_576));

    cluster
        .api::<ConfigMap>()
        .patch("lemonade-defaults", &PatchParams::default(), &budget("640"))
        .await
        .unwrap();
    tokio::time::timeout(
        SYNC_TIMEOUT,
        await_condition(cluster.api::<Pod>(), "lemonade", |p: Option<&Pod>| {
            p.and_then(|p| {
                p.spec.as_ref()?.containers[0]
                    .resources
                    .as_ref()?
                    .requests
                    .clone()
            })
            .is_some_and(|r| r.get("memory").is_some_and(|q| q.0 == "640Mi"))
        }),
    )
    .await
    .expect("control never resized the pod once its need fit")
    .unwrap();
    assert!(control.may_resize(&address, &cluster.node, 640));
    assert_eq!(refusals(), 1);

    for (api, name) in installed {
        api.delete(&name, &DeleteParams::default()).await.unwrap();
    }
    cluster.delete_namespace().await;
}
