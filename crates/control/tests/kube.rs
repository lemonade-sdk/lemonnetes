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
use common::{Captured, DEPLOYMENT, MODEL, denial, deployment, key_hash, model, user};
use control::crd::{self, Class, EngineKind, Model, ModelDeployment, Session, Tool, User};
use control::policy::Denial;
use control::{Agentgateway, Control, DEFAULT_MAX_SESSION_LIFETIME, ErrorCode, TraceId};
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Node, Pod, Secret, Service};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::api::events::v1::Event;
use k8s_openapi::api::rbac::v1::{Role, RoleBinding};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ManagedFieldsEntry, Time};
use k8s_openapi::jiff::{SignedDuration, Timestamp};
use kube::api::{
    ApiResource, DeleteParams, DynamicObject, ListParams, Patch, PatchParams, PostParams,
};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::core::GroupVersionKind;
use kube::discovery::{self, Scope};
use kube::runtime::wait::{await_condition, conditions};
use kube::{Api, Client, Config, Resource, ResourceExt};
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
        let (control, mut running) = Control::start(
            config,
            &self.namespace,
            DEFAULT_MAX_SESSION_LIFETIME,
            None,
            None,
        )
        .unwrap();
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
                    "ports": [{"name": "http", "port": 8080}],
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
    async fn until_tool_conditions(&self, name: &str, expected: [(&str, &str, &str); 1]) {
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

    /// Waits up to `within` until agentgateway's configuration in `ConfigMap` `l8s-agentgateway`
    /// has a route for each of `routes`' target lists.
    async fn until_tools_configured(&self, routes: Value, within: Duration) {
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
            within,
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

/// A change the API server is asked for: `Create` an object, or `Merge` a patch into one by name.
enum Change<'a> {
    Create(Value),
    Merge(&'a str, Value),
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
#[expect(clippy::too_many_lines, reason = "one change a row")]
async fn the_api_server_admits_only_what_the_crds_allow() {
    use Change::{Create, Merge};
    let cluster = Cluster::connect().await;
    let bob = cluster.create(&user("bob", &["finance"])).await;
    let key = String::from(key_hash("key-b"));
    cluster
        .create(&common::session("key-b", &bob, &["finance"]))
        .await;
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
    let object = |kind: &str, name: &str, spec: Value| json!({"apiVersion": "l8s.lemonade-server.ai/v1alpha1", "kind": kind, "metadata": {"name": name}, "spec": spec});
    let pinned = "ab".repeat(32);
    let checkpoint = |file: &str, sha256: &str| json!({"checkpoint": "unsloth/Qwen3-0.6B-GGUF:Q4_0", "files": {file: sha256}});
    let main = json!({"main": checkpoint("Qwen3-0.6B-Q4_0.gguf", &pinned)});
    let a_model = |checkpoints: Value, more: Value| {
        let mut spec = json!({"name": MODEL, "recipe": "llamacpp", "checkpoints": checkpoints, "approvedFor": []});
        spec.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        Create(object("Model", "refused", spec))
    };
    let mut unserved =
        serde_json::to_value(cluster.here(&deployment("unserved", &cluster.node, &[]))).unwrap();
    unserved["spec"]
        .as_object_mut()
        .unwrap()
        .remove("engineService");
    let runner = json!({
        "server": {"service": {"name": "runner"}, "port": 8080},
        "capabilities": {"internet": false},
        "approvedFor": ["finance"],
        "isolation": "perCall",
        "tools": [{"name": "run", "description": "Runs code.", "inputSchema": {"type": "object"}}],
    });
    let a_tool = |field: &str, value: Value| {
        let mut spec = runner.clone();
        if value.is_null() {
            spec.as_object_mut().unwrap().remove(field);
        } else {
            spec[field] = value;
        }
        Create(object("Tool", "refused", spec))
    };
    let run =
        |description: String| json!({"name": "run", "description": description, "inputSchema": {}});
    let tools = |tools: Value| json!({"spec": {"tools": tools}});
    let user_kind = ApiResource::erase::<User>(&());
    let session_kind = ApiResource::erase::<Session>(&());
    let model_kind = ApiResource::erase::<Model>(&());
    let deployment_kind = ApiResource::erase::<ModelDeployment>(&());
    let tool_kind = ApiResource::erase::<Tool>(&());
    // Each row: the kind, the change, and "" if it's admitted or the refusal's words, and a field
    // of what's stored after an admitted one.
    let rows = vec![
        (
            &user_kind,
            Create(object(
                "User",
                "mallory",
                json!({"clearance": ["top secret"]}),
            )),
            "spec.clearance[0]",
            None,
        ),
        (
            &user_kind,
            Create(object(
                "User",
                "dee",
                json!({"clearance": ["finance", "finance"]}),
            )),
            "Duplicate value",
            None,
        ),
        (
            &session_kind,
            Merge(&key, json!({"spec": {"label": ["finance", "legal"]}})),
            "a session never changes",
            None,
        ),
        (
            &session_kind,
            Merge(&key, json!({"spec": {"expiresAt": "2099-01-01T00:00:00Z"}})),
            "a session never changes",
            None,
        ),
        (
            &deployment_kind,
            Create(unserved),
            "spec.engineService: Required value",
            None,
        ),
        (
            &deployment_kind,
            Merge(DEPLOYMENT, json!({"spec": {"node": "elsewhere"}})),
            "a ModelDeployment never changes",
            None,
        ),
        (
            &deployment_kind,
            Merge(DEPLOYMENT, json!({"spec": {"model": "another"}})),
            "a ModelDeployment never changes",
            None,
        ),
        (
            &deployment_kind,
            Merge(
                DEPLOYMENT,
                json!({"spec": {"engineService": {"name": "elsewhere"}}}),
            ),
            "a ModelDeployment never changes",
            None,
        ),
        // Tags are a set: their order is no change, and none repeats.
        (
            &deployment_kind,
            Merge(
                DEPLOYMENT,
                json!({"spec": {"trustedFor": ["finance", "legal"]}}),
            ),
            "",
            None,
        ),
        (
            &deployment_kind,
            Merge(
                DEPLOYMENT,
                json!({"spec": {"trustedFor": ["finance", "hr"]}}),
            ),
            "a ModelDeployment never changes",
            None,
        ),
        (
            &deployment_kind,
            Merge(DEPLOYMENT, json!({"spec": {"trustedFor": []}})),
            "a ModelDeployment never changes",
            None,
        ),
        (
            &deployment_kind,
            Merge(
                DEPLOYMENT,
                json!({"spec": {"trustedFor": ["finance", "finance"]}}),
            ),
            "Duplicate value",
            None,
        ),
        (
            &model_kind,
            a_model(
                json!({"main": checkpoint("Qwen3-0.6B-Q4_0.gguf", "latest")}),
                json!({}),
            ),
            "should match",
            None,
        ),
        (
            &model_kind,
            a_model(
                json!({"main": checkpoint("../secrets.gguf", &pinned)}),
                json!({}),
            ),
            "no part of it is . or starts with ..",
            None,
        ),
        (
            &model_kind,
            a_model(
                json!({"main": {"checkpoint": "unsloth/Qwen3-0.6B-GGUF:Q4_0", "files": {}}}),
                json!({}),
            ),
            "files",
            None,
        ),
        (
            &model_kind,
            a_model(
                json!({"mmproj": checkpoint("mmproj.gguf", &pinned)}),
                json!({}),
            ),
            "every model has a main checkpoint",
            None,
        ),
        (
            &model_kind,
            a_model(
                json!({"main": checkpoint("a.gguf", &pinned), "Main-2": checkpoint("b.gguf", &pinned)}),
                json!({}),
            ),
            "a role is lowercase letters",
            None,
        ),
        (
            &model_kind,
            a_model(
                main.clone(),
                json!({"sampling": {"top_k": 5_000_000_000u64}}),
            ),
            "must be of type integer with format int32 in spec.sampling.top_k",
            None,
        ),
        (
            &model_kind,
            a_model(
                main.clone(),
                json!({"thinkingSampling": {"top_k": 5_000_000_000u64}}),
            ),
            "must be of type integer with format int32 in spec.thinkingSampling.top_k",
            None,
        ),
        (
            &model_kind,
            a_model(main.clone(), json!({"sampling": {"top_k": -1}})),
            "spec.sampling.top_k in body should be greater than or equal to 0",
            None,
        ),
        (
            &model_kind,
            a_model(main.clone(), json!({"sampling": {"temperature": -0.5}})),
            "spec.sampling.temperature in body should be greater than or equal to 0",
            None,
        ),
        (
            &model_kind,
            a_model(main.clone(), json!({"sampling": {"top_p": 1.5}})),
            "spec.sampling.top_p in body should be less than or equal to 1",
            None,
        ),
        (
            &model_kind,
            a_model(main.clone(), json!({"thinkingSampling": {"min_p": -0.1}})),
            "spec.thinkingSampling.min_p in body should be greater than or equal to 0",
            None,
        ),
        (
            &model_kind,
            a_model(
                main.clone(),
                json!({"sampling": {"presence_penalty": 1e39}}),
            ),
            "spec.sampling.presence_penalty in body should be less than or equal to",
            None,
        ),
        (
            &model_kind,
            a_model(main.clone(), json!({"labels": ["vision", "vision"]})),
            "Duplicate value",
            None,
        ),
        (
            &model_kind,
            Create(object(
                "Model",
                "unpinned",
                json!({"name": "Qwen3-0.6B-vLLM", "recipe": "vllm", "approvedFor": [], "checkpoints": {"main": {"checkpoint": "Qwen/Qwen3-0.6B"}}}),
            )),
            "",
            Some(("/spec/source", json!("huggingface"))),
        ),
        (
            &model_kind,
            Merge("qwen3", json!({"spec": {"source": "modelscope"}})),
            "immutable",
            None,
        ),
        (
            &model_kind,
            Merge(
                "qwen3",
                json!({"spec": {"checkpoints": {"main": checkpoint("Qwen3-0.6B-Q4_0.gguf", &"cd".repeat(32))}}}),
            ),
            "immutable",
            None,
        ),
        (
            &model_kind,
            Merge(
                "qwen3",
                json!({"spec": {"approvedFor": ["finance", "legal"]}}),
            ),
            "",
            None,
        ),
        (
            &model_kind,
            Merge("qwen3", json!({"spec": {"approvedFor": ["finance", "hr"]}})),
            "immutable",
            None,
        ),
        (
            &model_kind,
            Merge("qwen3", json!({"spec": {"approvedFor": []}})),
            "immutable",
            None,
        ),
        (
            &model_kind,
            Merge(
                "qwen3",
                json!({"spec": {"approvedFor": ["finance", "finance"]}}),
            ),
            "Duplicate value",
            None,
        ),
        // Lemonade's options pass through untouched.
        (
            &model_kind,
            Merge(
                "qwen3",
                json!({"spec": {"recipe": "llamacpp-hrx", "labels": ["vision"], "recipeOptions": {"ctx_size": 8192, "llamacpp_args": "--no-mmap"}}}),
            ),
            "",
            Some((
                "/spec/recipeOptions",
                json!({"ctx_size": 8192, "llamacpp_args": "--no-mmap"}),
            )),
        ),
        (
            &tool_kind,
            Create(object("Tool", "code_runner", runner.clone())),
            "DNS label",
            None,
        ),
        (
            &tool_kind,
            a_tool("tools", Value::Null),
            "spec.tools: Required value",
            None,
        ),
        (
            &tool_kind,
            a_tool("tools", json!([])),
            "should have at least 1 items",
            None,
        ),
        (
            &tool_kind,
            a_tool(
                "tools",
                json!([{"name": "run code", "description": "x", "inputSchema": {}}]),
            ),
            "should match",
            None,
        ),
        (
            &tool_kind,
            a_tool("tools", json!([{"name": "run", "inputSchema": {}}])),
            "description: Required value",
            None,
        ),
        (
            &tool_kind,
            a_tool("tools", json!([{"name": "run", "description": "x"}])),
            "inputSchema: Required value",
            None,
        ),
        (
            &tool_kind,
            a_tool("tools", json!([run("a".to_owned()), run("b".to_owned())])),
            "Duplicate value",
            None,
        ),
        (
            &tool_kind,
            a_tool("tools", json!([run("x".repeat(4097))])),
            "4096",
            None,
        ),
        (
            &tool_kind,
            a_tool(
                "tools",
                json!([run("x".repeat(4096)), {"name": "list", "description": "x".repeat(4096), "inputSchema": {}}, {"name": "stop", "description": "x", "inputSchema": {}}]),
            ),
            "spec.tools: Invalid value: a Tool's descriptions hold at most 8,192 characters together",
            None,
        ),
        (
            &tool_kind,
            a_tool("capabilities", json!({})),
            "internet",
            None,
        ),
        (
            &tool_kind,
            a_tool("isolation", json!("shared")),
            "isolation",
            None,
        ),
        (
            &tool_kind,
            a_tool("isolation", json!("perLabel")),
            "spec.isolation: Invalid value: isolation perLabel is built only for a Tool",
            None,
        ),
        (
            &tool_kind,
            Create(object("Tool", "runner", runner.clone())),
            "",
            Some(("/spec/server/path", json!("/mcp"))),
        ),
        (
            &tool_kind,
            Merge(
                "runner",
                json!({"spec": {"approvedFor": ["finance", "legal"]}}),
            ),
            "only each tool's description and inputSchema change",
            None,
        ),
        (
            &tool_kind,
            Merge(
                "runner",
                json!({"spec": {"capabilities": {"internet": true}}}),
            ),
            "only each tool's description and inputSchema change",
            None,
        ),
        (
            &tool_kind,
            Merge("runner", json!({"spec": {"server": {"port": 9090}}})),
            "only each tool's description and inputSchema change",
            None,
        ),
        (
            &tool_kind,
            Merge("runner", json!({"spec": {"isolation": "perLabel"}})),
            "only each tool's description and inputSchema change",
            None,
        ),
        (
            &tool_kind,
            Merge(
                "runner",
                tools(json!([{"name": "export", "description": "x", "inputSchema": {}}])),
            ),
            "only each tool's description and inputSchema change",
            None,
        ),
        (
            &tool_kind,
            Merge(
                "runner",
                tools(
                    json!([{"name": "run", "description": "Runs Python.", "inputSchema": {"type": "object", "properties": {"code": {"type": "string", "description": "A Python program."}}}}]),
                ),
            ),
            "",
            Some((
                "/spec/tools/0/inputSchema/properties/code/description",
                json!("A Python program."),
            )),
        ),
    ];
    for (kind, change, refused, stored) in rows {
        let api: Api<DynamicObject> =
            Api::namespaced_with(cluster.client.clone(), &cluster.namespace, kind);
        let (what, result) = match change {
            Create(object) => (
                object.to_string(),
                api.create(
                    &PostParams::default(),
                    &serde_json::from_value(object).unwrap(),
                )
                .await,
            ),
            Merge(name, change) => (
                format!("{name}: {change}"),
                api.patch(name, &PatchParams::default(), &Patch::Merge(&change))
                    .await,
            ),
        };
        let what: String = what.chars().take(300).collect();
        if refused.is_empty() {
            let object =
                serde_json::to_value(result.unwrap_or_else(|e| panic!("{what}: {e}"))).unwrap();
            if let Some((field, value)) = stored {
                assert_eq!(object.pointer(field), Some(&value), "{what}");
            }
        } else {
            let (code, message) = refusal(result);
            assert_eq!(code, 422, "{what}: {message}");
            assert!(
                message.contains(refused),
                "{what}: {refused} not in {message}"
            );
        }
    }
    let (code, message) = refusal(
        cluster
            .api::<ModelDeployment>()
            .patch_status(
                DEPLOYMENT,
                &PatchParams::apply("l8s-control-test"),
                &Patch::Apply(json!({
                    "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
                    "kind": "ModelDeployment",
                    "status": {"conditions": [{
                        "type": "Ready", "status": "Maybe", "reason": "not a reason",
                        "message": "", "lastTransitionTime": "2026-01-01T00:00:00Z",
                    }]},
                })),
            )
            .await,
    );
    assert_eq!(code, 422, "{message}");
    assert!(
        message.contains("status.conditions[0].status: Unsupported value: \"Maybe\"")
            && message.contains("status.conditions[0].reason: Invalid value: \"not a reason\""),
        "{message}"
    );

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
            assert!(spec.tools.is_empty(), "{spec:?}");
        }
    }
    // Helm's upgrade gives the Tool its tools; their names never change after.
    let named = |tool: &str| json!({"spec": {"tools": [{"name": tool, "description": "Fetches a page.", "inputSchema": {}}]}});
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
            denial(control.open_request(
                &key_hash("key-b"),
                TraceId::random(),
                None,
                None,
                Class::default()
            )),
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

/// A gateway pod of a release named `l8s` that no Node takes, so deleting it is immediate.
async fn gateway_pod(cluster: &Cluster, name: &str) {
    cluster
        .create(
            &serde_json::from_value::<Pod>(json!({
                "metadata": {"name": name, "labels": {"app.kubernetes.io/name": "l8s",
                    "app.kubernetes.io/instance": "l8s", "app.kubernetes.io/component": "gateway"}},
                "spec": {
                    "nodeSelector": {"l8s.lemonade-server.ai/test-nowhere": "true"},
                    "containers": [{"name": "gateway", "image": "registry.k8s.io/pause:3.10"}],
                },
            }))
            .unwrap(),
        )
        .await;
}

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn only_the_oldest_gateway_pod_writes_and_it_stops_at_its_sigterm() {
    let cluster = Cluster::connect().await;
    gateway_pod(&cluster, "l8s-gateway-z").await;
    // Creation times are whole seconds; the newer pod's name sorts first.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    gateway_pod(&cluster, "l8s-gateway-a").await;
    let bob = cluster.create(&user("bob", &["finance"])).await;
    let orphan = cluster
        .create(&deployment("engine-orphan", &cluster.node, &["finance"]))
        .await;
    let start = |pod: &str| {
        Control::start(
            cluster.config.clone(),
            &cluster.namespace,
            DEFAULT_MAX_SESSION_LIFETIME,
            None,
            Some(pod.to_owned()),
        )
        .unwrap()
    };
    let (old, _old_running) = start("l8s-gateway-z");
    let (new, _new_running) = start("l8s-gateway-a");
    cluster
        .until_conditions(
            "engine-orphan",
            [
                ("Accepted", "False", "ModelNotFound"),
                ("Ready", "False", "NotAccepted"),
            ],
        )
        .await;

    old.stop_writing();
    lemonade(&cluster).await;
    let told = || async {
        let pod = cluster.api::<Pod>().get("lemonade").await.unwrap();
        pod.annotations()
            .contains_key("l8s.lemonade-server.ai/defaults")
    };
    let mut expired = common::session("key-b", &bob, &["finance"]);
    expired.spec.expires_at = Time(Timestamp::now() - SignedDuration::from_mins(1));
    let expired = cluster.create(&expired).await;
    cluster.create(&model("qwen3", MODEL, &["finance"])).await;
    for control in [&old, &new] {
        until_decided(|| control.conditions(&orphan)[0].1, |accepted| *accepted).await;
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    let held = cluster
        .api::<ModelDeployment>()
        .get("engine-orphan")
        .await
        .unwrap();
    let accepted = held.status.as_ref().unwrap().conditions.iter();
    assert!(
        accepted
            .filter(|c| c.type_ == "Accepted")
            .all(|c| c.reason == "ModelNotFound"),
        "neither wrote: the old one stopped, and the new one waits for it to go"
    );
    assert!(
        cluster
            .api::<Session>()
            .get_opt(&expired.name_any())
            .await
            .unwrap()
            .is_some(),
        "neither swept"
    );
    assert!(
        !told().await,
        "neither told Lemonade's pod: the held one waits too"
    );

    cluster
        .api::<Pod>()
        .delete("l8s-gateway-z", &DeleteParams::default())
        .await
        .unwrap();
    cluster
        .until_conditions(
            "engine-orphan",
            [
                ("Accepted", "True", "Applied"),
                ("Ready", "False", "NoEndpointSlices"),
            ],
        )
        .await;
    cluster
        .until_gone(&expired, "the new one never swept once the old pod went")
        .await;
    let deadline = Instant::now() + SYNC_TIMEOUT;
    while !told().await {
        assert!(
            Instant::now() < deadline,
            "the new one never told Lemonade's pod"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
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
                ("Ready", "False", "NotAccepted"),
            ],
        )
        .await;
    cluster
        .until_conditions(
            "engine-copy",
            [
                ("Accepted", "False", "DuplicateModelName"),
                ("Ready", "False", "NotAccepted"),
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
async fn a_refused_model_yields_one_warning_event_on_controls_rbac() {
    let cluster = Cluster::connect().await;
    let installed = cluster.apply(RBAC).await;
    let account = format!(
        "system:serviceaccount:{}:{CONTROL_ACCOUNT}",
        cluster.namespace
    );
    cluster.configure(true).await;
    cluster
        .create(&model("qwen3-copy", MODEL, &["finance"]))
        .await;
    let mut copy = deployment("engine-copy", &cluster.node, &["finance"]);
    copy.spec.model = "qwen3-copy".to_owned();
    cluster.create(&copy).await;
    let (_control, _running) = cluster
        .control(impersonating(cluster.config.clone(), &account, &[]))
        .await;
    cluster
        .until_conditions(
            "engine-copy",
            [
                ("Accepted", "False", "DuplicateModelName"),
                ("Ready", "False", "NotAccepted"),
            ],
        )
        .await;
    let events = cluster.api::<Event>();
    let about_copy = || async {
        events
            .list(&ListParams::default())
            .await
            .unwrap()
            .items
            .into_iter()
            .filter(|e| e.regarding.as_ref().and_then(|r| r.name.as_deref()) == Some("engine-copy"))
            .map(|e| {
                (
                    e.type_.unwrap(),
                    e.reason.unwrap(),
                    e.reporting_controller.unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    let deadline = Instant::now() + SYNC_TIMEOUT;
    while about_copy().await.is_empty() {
        assert!(Instant::now() < deadline, "no Event of the refused Model");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // Every deployment is judged again at a Model's change; a condition that holds tells no more.
    cluster
        .create(&model("qwen3-other", "Qwen3-other", &["finance"]))
        .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        about_copy().await,
        [(
            "Warning".to_owned(),
            "DuplicateModelName".to_owned(),
            "l8s-control".to_owned()
        )]
    );

    for (api, name) in installed {
        api.delete(&name, &DeleteParams::default()).await.unwrap();
    }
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
    let runner: Tool = serde_json::from_value(json!({
            "metadata": {"name": "runner"},
            "spec": {
                "server": {"service": {"name": "runner"}, "port": 8080},
                "capabilities": {"internet": false},
                "approvedFor": ["finance"],
                "isolation": "perCall",
                "tools": [{"name": "run", "description": "Runs code.", "inputSchema": {"type": "object"}}],
            },
        }))
        .unwrap();
    cluster.create(&runner).await;
    let (control, _running) = Control::start(
        impersonating(cluster.config.clone(), &account, &[]),
        &cluster.namespace,
        DEFAULT_MAX_SESSION_LIFETIME,
        Some(Agentgateway {
            config_map: "l8s-agentgateway".to_owned(),
            cluster_domain: "cluster.local".to_owned(),
        }),
        None,
    )
    .unwrap();
    tokio::time::timeout(SYNC_TIMEOUT, control.synced())
        .await
        .expect("control's caches never synced");

    cluster
        .until_tool_conditions("runner", [("Ready", "False", "NoEndpointSlices")])
        .await;
    let host = format!(
        "http://runner.{}.svc.cluster.local.:8080/mcp",
        cluster.namespace
    );
    let routes = json!([[{"name": "runner", "mcp": {"host": host}}]]);
    cluster
        .until_tools_configured(routes.clone(), SYNC_TIMEOUT)
        .await;
    cluster
        .api::<ConfigMap>()
        .patch(
            "l8s-agentgateway",
            &PatchParams::default(),
            &Patch::Merge(json!({"data": null})),
        )
        .await
        .unwrap();
    // Control applies it again every 30 s.
    cluster
        .until_tools_configured(routes, Duration::from_secs(35))
        .await;

    cluster
        .api::<Tool>()
        .delete("runner", &DeleteParams::default())
        .await
        .unwrap();
    cluster
        .until_tools_configured(json!([]), SYNC_TIMEOUT)
        .await;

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
/// Lemonade's `ConfigMap` and a paused pod with its labels, which mounts it.
async fn lemonade(cluster: &Cluster) -> (ConfigMap, Pod) {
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
    let pod = cluster.create(&paused(cluster, "lemonade", &labels)).await;
    (config_map, pod)
}

fn paused(cluster: &Cluster, name: &str, labels: &Value) -> Pod {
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
}

async fn lemonade_pods(cluster: &Cluster) -> (ConfigMap, Pod, String) {
    let (config_map, pod) = lemonade(cluster).await;
    cluster
        .create(&paused(
            cluster,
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
    let told = cluster.api::<Pod>().get("lemonade").await.unwrap();
    assert_eq!(pod.uid(), told.uid());
    let managers = |wrote: &dyn Fn(&ManagedFieldsEntry) -> bool| -> Vec<String> {
        told.managed_fields()
            .iter()
            .filter(|entry| wrote(entry))
            .filter_map(|entry| entry.manager.clone())
            .collect()
    };
    assert_eq!(
        managers(&|entry| entry.subresource.as_deref() == Some("resize")),
        ["l8s-control"]
    );
    assert_eq!(
        managers(
            &|entry| entry.fields_v1.as_ref().is_some_and(|fields| fields
                .0
                .to_string()
                .contains("l8s.lemonade-server.ai/defaults"))
        ),
        ["l8s-control"]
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

#[tokio::test]
#[ignore = "needs a Kubernetes API server (L8S_KUBECONFIG)"]
async fn a_resize_past_the_nodes_memory_is_refused_until_the_need_fits() {
    let (captured, _guard) = Captured::install();
    let refused = || captured.text().contains("Kubernetes refused to resize");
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
    let (_control, _running) = cluster
        .control(impersonating(cluster.config.clone(), &account, &[]))
        .await;
    tokio::time::timeout(SYNC_TIMEOUT, async {
        while !refused() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("the API server never refused the resize");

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

    for (api, name) in installed {
        api.delete(&name, &DeleteParams::default()).await.unwrap();
    }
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
