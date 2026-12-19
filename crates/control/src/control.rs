use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use k8s_openapi::api::core::v1::Node;
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::jiff::Timestamp;
use kube::api::{Api, DeleteParams, Preconditions};
use kube::runtime::reflector::{ObjectRef, Store};
use kube::runtime::watcher;
use kube::{Resource, ResourceExt};
use policy::{Denial, Label};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::call::{
    Answer, Candidate, ErrorCode, ErrorReply, KeyHolder, ListedModel, ModelList, RequestOpened,
    ThinkingSwitch,
};
use crate::crd::{
    ENGINE_LABEL, EngineKind, HOST_KIND_LABEL, Model, ModelDeployment, Session, TAG_LABEL_PREFIX,
    Thinking, Tool, User,
};
use crate::lemonades::mib;
use crate::sync::Mutex;
use crate::watch::api_failure;
use crate::wire::{KeyHash, Name};

mod tools;

pub use tools::TAGS_HEADER;

/// How long a kind may fail before control stops deciding from its cache. An API server that
/// stops answering fails each kind's round-trip within 15 s, so while it doesn't answer, a
/// revocation takes effect within 80 s.
pub const STALE_AFTER: Duration = Duration::from_secs(60);
/// The longest a session lives unless the operator sets another maximum: 30 days.
pub const DEFAULT_MAX_SESSION_LIFETIME: Duration = Duration::from_hours(30 * 24);
/// The kinds `Control::start` watches, one per field of `Stores`.
const WATCHED: usize = 7;
/// The conditions control writes into a `ModelDeployment`'s or a `Tool`'s status.
pub(crate) const CONDITION_TYPES: [&str; 2] = ["Accepted", "Ready"];

/// A resize of a Lemonade pod's memory request that the API server refused as past its Node's
/// allocatable memory, in MiB, as the refusal counts them: the pod's whole request, and the Node's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryRefusal {
    pub needed_mib: u64,
    pub allocatable_mib: u64,
}

/// A refused resize, with the memory request asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Refused {
    wanted_mib: u64,
    refusal: MemoryRefusal,
}

/// The caches control decides from: kube's reflector stores, one per kind.
#[derive(Clone)]
pub struct Stores {
    pub users: Store<User>,
    pub sessions: Store<Session>,
    pub models: Store<Model>,
    pub deployments: Store<ModelDeployment>,
    pub nodes: Store<Node>,
    pub endpoint_slices: Store<EndpointSlice>,
    pub tools: Store<Tool>,
}

/// The policy decision point, run inside the gateway's process. It decides on metadata only:
/// every argument is a `Name`, a `KeyHash`, or a request number, so no call can carry prompt or
/// output content.
#[derive(Clone)]
pub struct Control {
    inner: Arc<Inner>,
}

struct Inner {
    namespace: String,
    max_session_lifetime: Duration,
    stores: Stores,
    sessions: Api<Session>,
    requests: Mutex<Requests>,
    /// Ticks on every change to the caches, and when a watch fails or recovers: the timer
    /// re-reads its next deadline.
    updates: watch::Sender<u64>,
    /// The kinds whose watch has listed everything once.
    listed: watch::Sender<BTreeSet<String>>,
    /// Since when each kind has failed, by what showed it.
    failing: Mutex<BTreeMap<(String, Shown), Instant>>,
    /// By endpoint, the engines its Lemonade has registered, as the gateway last read them; a
    /// change updates the deployments' statuses.
    registered: watch::Sender<BTreeMap<String, BTreeSet<String>>>,
    /// By endpoint, the engines its Lemonade has loaded, as the gateway last read them.
    loaded: watch::Sender<BTreeMap<String, BTreeSet<String>>>,
    /// By Lemonade pod address, as `lemonades` last read it: whether the kubelet hasn't yet given
    /// it the memory its engines need, and the engines its `ConfigMap` lists.
    memory: watch::Sender<BTreeMap<String, (bool, BTreeSet<String>)>>,
    /// By Lemonade pod address, the resize of its memory request the API server last refused.
    refused: watch::Sender<BTreeMap<String, Refused>>,
    /// The endpoint of every Lemonade pod, a stopping one's included, as `lemonades` reads them.
    lemonades: watch::Sender<BTreeSet<String>>,
}

/// What showed a kind failing: its watch, or a round-trip of control's own, each cleared only by
/// its own success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Shown {
    Watch,
    RoundTrip,
}

#[derive(Default)]
struct Requests {
    next: u64,
    open: BTreeMap<u64, Request>,
}

impl Requests {
    /// `request`, if `holder`'s session owns it as the same object it was opened under: a
    /// gateway acts only on requests of sessions whose keys pass through it.
    fn of(&mut self, request: u64, holder: &Holder) -> Option<&mut Request> {
        self.open.get_mut(&request).filter(|r| {
            r.session == holder.session.name_any() && r.session_uid == holder.session.uid()
        })
    }
}

struct Request {
    /// The `Session`'s name: its key hash.
    session: String,
    session_uid: Option<String>,
    user_uid: Option<String>,
    /// The model the client named, which every deployment it starts on must serve.
    model: Option<String>,
    /// The gateway's route it came on, which a replica it starts on must serve.
    route: Option<String>,
    started: Option<Started>,
}

/// What a started request runs on: its Node and `Model` by UID, and its deployment, by UID and by
/// the engine it is a version of.
struct Started {
    deployment: String,
    deployment_uid: Option<String>,
    version_of: String,
    model: String,
    model_uid: Option<String>,
    node: String,
    node_uid: Option<String>,
    /// The labels its Node had to carry when it started, which it must still carry, even once
    /// its deployment is gone.
    trust: Vec<(String, String)>,
}

/// A session and the person it belongs to, as the caches have them now.
struct Holder {
    session: Arc<Session>,
    user: Arc<User>,
    label: Label,
}

/// A `ModelDeployment` with its `Model` and Node resolved, as control places work on it.
struct Engine {
    name: String,
    uid: Option<String>,
    model_uid: Option<String>,
    model_created: Option<Timestamp>,
    served: String,
    /// The one label it serves: its `trustedFor` within its `Model`'s `approvedFor`.
    label: Label,
    node: String,
    node_uid: Option<String>,
    /// The Node as one read of the cache had it, which both `node_uid` and readiness come from.
    node_seen: Option<Arc<Node>>,
    /// The engine this deployment is a version of: its `ENGINE_LABEL` label, else its name.
    version_of: String,
    /// The `metadata.name` of its `Model`.
    model: String,
    /// With a host kind, the labels its Node must carry, each as `(key, value)`: the kind's, then
    /// each tag's of its label.
    trust: Vec<(String, String)>,
    thinking: Option<ThinkingSwitch>,
    /// A server of its own, in a pod of its own: ready by its endpoint alone.
    replica: bool,
    /// The routes it serves, by path, if its `Model` lists them; otherwise every route.
    routes: Option<Vec<String>>,
    slots: Option<usize>,
}

/// The first of `trust`'s labels, as `key=value`, that `node` lacks.
fn lacking(node: Option<&Node>, trust: &[(String, String)]) -> Option<String> {
    let labels = node.and_then(|n| n.metadata.labels.as_ref());
    trust
        .iter()
        .find(|(key, value)| labels.and_then(|l| l.get(key)) != Some(value))
        .map(|(key, value)| format!("{key}={value}"))
}

impl Candidate {
    fn new(engine: Engine, endpoint: String) -> Self {
        Self {
            deployment: engine.name,
            model: engine.served,
            model_created: engine.model_created,
            node: engine.node,
            endpoint,
            thinking: engine.thinking,
            replica: engine.replica,
            slots: engine.slots,
        }
    }
}

/// Why control doesn't place work on a `ModelDeployment` at all.
enum Unaccepted {
    ModelNotFound,
    DuplicateModelName { served: String },
}

/// Why an accepted engine can't take work now.
enum Unready {
    NodeNotFound,
    NodeNotTrusted {
        label: String,
    },
    NodeNotReady,
    NodeCordoned,
    NoEngineService,
    NoEndpointSlices {
        service: String,
    },
    EndpointNotReady {
        service: String,
    },
    EndpointOnOtherNode {
        service: String,
    },
    EndpointWithoutPort {
        service: String,
    },
    NotRegistered {
        endpoint: String,
    },
    WaitingForMemory {
        endpoint: String,
    },
    /// At its endpoint, its pod's memory request and its Node's allocatable memory, in MiB.
    MemoryPastNode(String, u64, u64),
    Unlisted {
        endpoint: String,
    },
}

impl Control {
    /// Control over `stores`, deleting expired sessions through `sessions`; no session lives past
    /// `max_session_lifetime` from its creation. A caller that fills `stores` itself passes each
    /// event to `observe`, as `start`'s watches do.
    pub fn new(
        stores: Stores,
        sessions: Api<Session>,
        namespace: &str,
        max_session_lifetime: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                namespace: namespace.to_owned(),
                max_session_lifetime,
                stores,
                sessions,
                requests: Mutex::default(),
                updates: watch::Sender::new(0),
                listed: watch::Sender::new(BTreeSet::new()),
                failing: Mutex::default(),
                registered: watch::Sender::new(BTreeMap::new()),
                loaded: watch::Sender::new(BTreeMap::new()),
                memory: watch::Sender::new(BTreeMap::new()),
                refused: watch::Sender::new(BTreeMap::new()),
                lemonades: watch::Sender::new(BTreeSet::new()),
            }),
        }
    }

    /// The namespace control decides for.
    pub(crate) fn namespace(&self) -> &str {
        &self.inner.namespace
    }

    /// Ticks on every change to the caches, so a caller waiting for an engine to turn ready
    /// decides again.
    pub fn updates(&self) -> watch::Receiver<u64> {
        self.inner.updates.subscribe()
    }

    /// Records an event of `K`'s watch, once its store has applied it.
    pub fn observe<K>(&self, event: &Result<watcher::Event<K>, watcher::Error>)
    where
        K: Resource<DynamicType = ()>,
    {
        let kind = K::kind(&());
        match event {
            Err(_) => {
                self.failed(&kind, Shown::Watch);
                return;
            }
            // kube's watcher starts each list with `Init` before it reaches the API server, so
            // only a complete list, or a change, shows that the watch works again.
            Ok(watcher::Event::Init | watcher::Event::InitApply(_)) => return,
            Ok(watcher::Event::InitDone) => {
                self.inner
                    .listed
                    .send_if_modified(|kinds| kinds.insert(kind.to_string()));
            }
            Ok(watcher::Event::Delete(_) | watcher::Event::Apply(_)) => {}
        }
        self.inner
            .failing
            .lock()
            .remove(&(kind.to_string(), Shown::Watch));
        self.inner.updates.send_modify(|count| *count += 1);
    }

    /// Records that `kind`'s watch, or a round-trip for it, as `by` says, failed. The first
    /// failure's time stands until that same source shows it works again.
    pub(crate) fn failed(&self, kind: &str, by: Shown) {
        let new = {
            let mut failing = self.inner.failing.lock();
            let key = (kind.to_owned(), by);
            let new = !failing.contains_key(&key);
            failing.entry(key).or_insert_with(Instant::now);
            new
        };
        if new {
            self.inner.updates.send_modify(|count| *count += 1);
        }
    }

    /// Records that a round-trip for `kind` was answered, so the API server works for it again.
    pub(crate) fn answered(&self, kind: &str) {
        let removed = self
            .inner
            .failing
            .lock()
            .remove(&(kind.to_owned(), Shown::RoundTrip))
            .is_some();
        if removed {
            self.inner.updates.send_modify(|count| *count += 1);
        }
    }

    /// Waits until every cache holds a complete list, which a decision needs: until then, a
    /// missing object reads as deleted. A cache whose watch has ended counts as done.
    pub async fn synced(&self) {
        let stores = &self.inner.stores;
        _ = tokio::join!(
            stores.users.wait_until_ready(),
            stores.sessions.wait_until_ready(),
            stores.models.wait_until_ready(),
            stores.deployments.wait_until_ready(),
            stores.nodes.wait_until_ready(),
            stores.endpoint_slices.wait_until_ready(),
            stores.tools.wait_until_ready(),
        );
    }

    /// Whether the caches can be decided from: all listed, and no watch failing past
    /// `STALE_AFTER`. The gateway's readiness.
    pub fn current(&self) -> Result<(), ErrorCode> {
        let listed = self.inner.listed.borrow().len() == WATCHED;
        let stale = self
            .inner
            .failing
            .lock()
            .values()
            .any(|since| since.elapsed() >= STALE_AFTER);
        if listed && !stale {
            Ok(())
        } else {
            Err(ErrorCode::Unavailable)
        }
    }

    fn get<K>(&self, store: &Store<K>, name: &str) -> Option<Arc<K>>
    where
        K: Resource<DynamicType = ()> + Clone,
    {
        store.get(&ObjectRef::new(name).within(&self.inner.namespace))
    }

    /// The session holding `key`, if it's live and its `User` is the one it was created for.
    fn holder(&self, key: &KeyHash) -> Result<Holder, ErrorReply> {
        self.current()?;
        let session = self
            .get(&self.inner.stores.sessions, &String::from(*key))
            .filter(|s| s.meta().deletion_timestamp.is_none())
            .ok_or(ErrorCode::InvalidApiKey)?;
        self.unexpired(&session)?;
        let user = self.owner(&session).map_err(|_| ErrorCode::InvalidApiKey)?;
        let label = Label::new(&session.spec.label);
        Ok(Holder {
            session,
            user,
            label,
        })
    }

    /// Whether `session` is before its `expiresAt`, and that within the maximum lifetime from
    /// its creation, whatever created it.
    fn unexpired(&self, session: &Session) -> Result<(), Denial> {
        let expires_at = session.spec.expires_at.0;
        if expires_at <= Timestamp::now() {
            return Err(Denial::SessionExpired);
        }
        let latest = self.latest(session);
        if expires_at > latest {
            return Err(Denial::ExpiryBeyondMaximum {
                latest: latest.to_string(),
            });
        }
        Ok(())
    }

    /// The latest `session` may expire: its creation plus the maximum lifetime.
    fn latest(&self, session: &Session) -> Timestamp {
        session
            .creation_timestamp()
            .map_or_else(Timestamp::now, |t| t.0)
            .checked_add(self.inner.max_session_lifetime)
            .unwrap_or(Timestamp::MAX)
    }

    /// The session's one owner, a `User` that is neither being deleted nor deleted and created
    /// again.
    fn owner(&self, session: &Session) -> Result<Arc<User>, Denial> {
        let [owner] = session.owner_references() else {
            return Err(Denial::UserRevoked);
        };
        if owner.kind != User::kind(&()) || owner.api_version != User::api_version(&()) {
            return Err(Denial::UserRevoked);
        }
        self.get(&self.inner.stores.users, &owner.name)
            .filter(|u| {
                u.uid().as_ref() == Some(&owner.uid) && u.meta().deletion_timestamp.is_none()
            })
            .ok_or(Denial::UserRevoked)
    }

    /// The deployment's engine, unless its `Model` is missing or an older `Model` is served
    /// under the same name.
    fn engine(&self, deployment: &ModelDeployment) -> Result<Engine, Unaccepted> {
        let spec = &deployment.spec;
        let model = self
            .get(&self.inner.stores.models, &spec.model)
            .ok_or(Unaccepted::ModelNotFound)?;
        let older = self.inner.stores.models.find(|other| {
            other.spec.name == model.spec.name
                && (other.creation_timestamp(), other.name_any())
                    < (model.creation_timestamp(), model.name_any())
        });
        if older.is_some() {
            return Err(Unaccepted::DuplicateModelName {
                served: model.spec.name.clone(),
            });
        }
        let node_seen = self.get(&self.inner.stores.nodes, &spec.node);
        let label = Label::new(&spec.trusted_for).meet(&Label::new(&model.spec.approved_for));
        let trust = spec
            .host_kind
            .iter()
            .flat_map(|kind| {
                std::iter::once((HOST_KIND_LABEL.to_owned(), kind.clone())).chain(label.tags().map(
                    |tag| {
                        (
                            format!("{TAG_LABEL_PREFIX}{}", tag.as_str()),
                            "true".to_owned(),
                        )
                    },
                ))
            })
            .collect();
        let fields = |sampling| match serde_json::to_value(sampling) {
            Ok(serde_json::Value::Object(fields)) => fields,
            _ => serde_json::Map::new(),
        };
        let thinking = (model.spec.thinking == Some(Thinking::Optional)).then(|| ThinkingSwitch {
            off: fields(&model.spec.sampling),
            on: fields(&model.spec.thinking_sampling),
        });
        Ok(Engine {
            name: deployment.name_any(),
            uid: deployment.uid(),
            model_uid: model.uid(),
            model_created: model.creation_timestamp().map(|t| t.0),
            served: model.spec.name.clone(),
            label,
            node: spec.node.clone(),
            node_uid: node_seen.as_ref().and_then(|n| n.uid()),
            node_seen,
            version_of: deployment
                .labels()
                .get(ENGINE_LABEL)
                .cloned()
                .unwrap_or_else(|| deployment.name_any()),
            model: spec.model.clone(),
            trust,
            thinking,
            replica: model.spec.engine == EngineKind::Replica,
            routes: model.spec.routes.clone(),
            slots: spec.slots.map(usize::from),
        })
    }

    /// The engine's address and port, from a ready endpoint of its Service on its node, once
    /// the Lemonade there has registered it; a replica's, from that endpoint alone.
    fn readiness(&self, deployment: &ModelDeployment, engine: &Engine) -> Result<String, Unready> {
        let endpoint = self.endpoint(deployment, engine)?;
        if engine.replica {
            return Ok(endpoint);
        }
        let host = endpoint
            .rsplit_once(':')
            .map_or(endpoint.as_str(), |(h, _)| h)
            .trim_matches(['[', ']']);
        // Lemonade's registrar registers a new engine only once its pod has the memory, which a
        // refused resize never gives it.
        let refused = self
            .inner
            .refused
            .borrow()
            .get(host)
            .map(|r| (r.refusal.needed_mib, r.refusal.allocatable_mib));
        let registered = self
            .inner
            .registered
            .borrow()
            .get(&endpoint)
            .is_some_and(|names| names.contains(&engine.name));
        if !registered {
            return Err(match refused {
                Some((needed, allocatable)) => {
                    Unready::MemoryPastNode(endpoint.clone(), needed, allocatable)
                }
                None => Unready::NotRegistered { endpoint },
            });
        }
        // Lemonade keeps a removed engine's registration, so one added back, as by a rollback, is
        // registered at once; until its pod has the memory its engines need, only an engine already
        // loaded takes work, and the gateway loads no other.
        // Read with the loads as they are now, so a hold ends as soon as the gateway reads that the
        // engines its list dropped have unloaded.
        let held = match self.inner.memory.borrow().get(host) {
            // An engine its Lemonade's list dropped, whose deployment an upgrade hasn't yet deleted,
            // takes no work, and so the gateway loads it no more while the registrar unloads it.
            Some((_, listed)) if !listed.contains(&engine.name) => {
                return Err(Unready::Unlisted { endpoint });
            }
            Some((short, listed)) => *short || self.draining(host, listed),
            None => false,
        };
        if held
            && !self
                .inner
                .loaded
                .borrow()
                .get(&endpoint)
                .is_some_and(|names| names.contains(&engine.name))
        {
            return Err(match refused {
                Some((needed, allocatable)) => {
                    Unready::MemoryPastNode(endpoint.clone(), needed, allocatable)
                }
                None => Unready::WaitingForMemory { endpoint },
            });
        }
        Ok(endpoint)
    }

    /// The engine's address and port, from a ready endpoint of its Service on its node.
    fn endpoint(&self, deployment: &ModelDeployment, engine: &Engine) -> Result<String, Unready> {
        let spec = &deployment.spec;
        // A stream is cut when its node's UID changes, so a node needs one to take work.
        let node = engine
            .node_seen
            .as_ref()
            .filter(|_| engine.node_uid.is_some())
            .ok_or(Unready::NodeNotFound)?;
        if let Some(label) = lacking(Some(node), &engine.trust) {
            return Err(Unready::NodeNotTrusted { label });
        }
        let ready = node
            .status
            .as_ref()
            .and_then(|s| s.conditions.as_ref())
            .is_some_and(|c| c.iter().any(|c| c.type_ == "Ready" && c.status == "True"));
        if !ready {
            return Err(Unready::NodeNotReady);
        }
        if node.spec.as_ref().and_then(|s| s.unschedulable) == Some(true) {
            return Err(Unready::NodeCordoned);
        }
        let service = spec
            .engine_service
            .as_ref()
            .ok_or(Unready::NoEngineService)?
            .name
            .clone();
        let slices = self.inner.stores.endpoint_slices.state_filter(|slice| {
            slice.labels().get("kubernetes.io/service-name") == Some(&service)
        });
        if slices.is_empty() {
            return Err(Unready::NoEndpointSlices { service });
        }
        let ready: Vec<(Option<&str>, Option<&String>, Option<i32>)> = slices
            .iter()
            .flat_map(|s| {
                let ports = s.ports.iter().flatten();
                let port = ports
                    .clone()
                    .find(|p| p.name.as_deref() == Some("http"))
                    .or_else(|| ports.clone().next().filter(|_| ports.count() == 1))
                    .and_then(|p| p.port);
                s.endpoints
                    .iter()
                    .flatten()
                    // Unset means ready, as kube-proxy reads it.
                    .filter(|e| e.conditions.as_ref().and_then(|c| c.ready) != Some(false))
                    .map(move |e| (e.node_name.as_deref(), e.addresses.first(), port))
            })
            .collect();
        // A pod that turned ready on another node before control saw it could be anything there.
        if ready.is_empty() {
            Err(Unready::EndpointNotReady { service })
        } else if ready.iter().any(|(on, ..)| *on != Some(spec.node.as_str())) {
            Err(Unready::EndpointOnOtherNode { service })
        } else {
            ready
                .into_iter()
                .filter_map(|(_, address, port)| Some((address?, port?)))
                .min()
                .map(|(address, port)| {
                    if address.contains(':') {
                        format!("[{address}]:{port}")
                    } else {
                        format!("{address}:{port}")
                    }
                })
                .ok_or(Unready::EndpointWithoutPort { service })
        }
    }

    /// Every accepted engine that `wanted` keeps, by name, with its readiness, which is looked
    /// up only for those.
    fn engines(&self, wanted: impl Fn(&Engine) -> bool) -> Vec<(Engine, Result<String, Unready>)> {
        let mut engines: Vec<(Engine, Result<String, Unready>)> = self
            .inner
            .stores
            .deployments
            .state()
            .iter()
            .filter_map(|d| {
                let engine = self.engine(d).ok().filter(&wanted)?;
                let readiness = self.readiness(d, &engine);
                Some((engine, readiness))
            })
            .collect();
        engines.sort_by(|a, b| a.0.name.cmp(&b.0.name));
        engines
    }

    /// The deployment's `Accepted` and `Ready` conditions, as (type, status, reason, message).
    pub fn conditions(
        &self,
        deployment: &ModelDeployment,
    ) -> [(&'static str, bool, &'static str, String); 2] {
        let [accepted, ready] = CONDITION_TYPES;
        let engine = match self.engine(deployment) {
            Ok(engine) => engine,
            Err(unaccepted) => {
                let (reason, message) = match unaccepted {
                    Unaccepted::ModelNotFound => (
                        "ModelNotFound",
                        "spec.model names no Model in this namespace".to_owned(),
                    ),
                    Unaccepted::DuplicateModelName { served } => (
                        "DuplicateModelName",
                        format!("an older Model is already served as {served}"),
                    ),
                };
                return [
                    (accepted, false, reason, message),
                    (ready, false, "NotAdmitted", String::new()),
                ];
            }
        };
        let serves = if engine.label == Label::public() {
            "serves public sessions only".to_owned()
        } else {
            format!("serves only sessions labeled {}", engine.label)
        };
        let node = &deployment.spec.node;
        let (status, reason, message) = match self.readiness(deployment, &engine) {
            Ok(_) => (true, "EngineReady", String::new()),
            Err(Unready::NodeNotFound) => (false, "NodeNotFound", format!("no Node {node}")),
            Err(Unready::NodeNotTrusted { label }) => (
                false,
                "NodeNotTrusted",
                format!("Node {node} isn't labeled {label}"),
            ),
            Err(Unready::NodeNotReady) => {
                (false, "NodeNotReady", format!("Node {node} isn't Ready"))
            }
            Err(Unready::NodeCordoned) => {
                (false, "NodeCordoned", format!("Node {node} is cordoned"))
            }
            Err(Unready::NoEngineService) => (
                false,
                "NoEngineService",
                "spec.engineService is unset, so control has no readiness signal".to_owned(),
            ),
            Err(Unready::NoEndpointSlices { service }) => (
                false,
                "NoEndpointSlices",
                format!("Service {service} has no EndpointSlice"),
            ),
            Err(Unready::EndpointNotReady { service }) => (
                false,
                "EndpointNotReady",
                format!("Service {service} has no ready endpoint"),
            ),
            Err(Unready::EndpointOnOtherNode { service }) => (
                false,
                "EndpointOnOtherNode",
                format!("Service {service} has ready endpoints on Nodes other than {node}"),
            ),
            Err(Unready::EndpointWithoutPort { service }) => (
                false,
                "EndpointWithoutPort",
                format!(
                    "Service {service}'s ready endpoints have no address, or no port named http or only port"
                ),
            ),
            Err(Unready::WaitingForMemory { endpoint }) => (
                false,
                "WaitingForMemory",
                format!(
                    "the Lemonade at {endpoint} has registered it, and its pod hasn't yet the memory its engines need, which control has resized it to, or still holds an engine its list dropped, whose answers end first"
                ),
            ),
            Err(Unready::MemoryPastNode(endpoint, needed_mib, allocatable_mib)) => (
                false,
                "MemoryPastNode",
                format!(
                    "the Lemonade at {endpoint} needs its pod to request {needed_mib} MiB of memory for its engines, which Kubernetes refuses as past its Node's allocatable {allocatable_mib} MiB, so it starts none it hasn't loaded: serve fewer engines on {node}, give them a smaller ctxSize, or lower engineParallel"
                ),
            ),
            Err(Unready::Unlisted { endpoint }) => (
                false,
                "Unlisted",
                format!(
                    "the Lemonade at {endpoint} no longer lists it, as an upgrade that changes or removes it goes on, so it takes no new work"
                ),
            ),
            Err(Unready::NotRegistered { endpoint }) => (
                false,
                "NotRegistered",
                format!(
                    "the Lemonade at {endpoint} hasn't registered it: its pod's register container logs say why, such as its model's files not matching their pins"
                ),
            ),
        };
        [
            (accepted, true, "Applied", serves),
            (ready, status, reason, message),
        ]
    }

    /// Whether `key` holds a live session whose `User` still exists, and who holds it; decides
    /// nothing else.
    pub fn check_key(&self, key: &KeyHash) -> Result<KeyHolder, ErrorReply> {
        self.holder(key).map(|holder| KeyHolder {
            user: holder.user.uid().unwrap_or_default(),
            label: holder.label,
        })
    }

    /// Records that a request under `key` was refused with `code` before it opened, as for its
    /// body, its fields, or the gateway's budget, so the audit log names whose request it was.
    pub fn refused_before_open(&self, key: &KeyHash, code: &'static str) {
        if let Ok(holder) = self.holder(key) {
            Audit::of("request_refused", &holder).write_reason(Some(code));
        }
    }

    /// Arrival-time authorization, before any prompt leaves the gateway: the request starts
    /// unbound, with the deployments it may run on. An explicit model with none is refused (no
    /// substitution); automatic routing (`model: None`) with none returns empty candidates. With
    /// `route`, a path, a model whose engines don't serve it is refused.
    pub fn open_request(
        &self,
        key: &KeyHash,
        model: Option<&Name>,
        route: Option<&str>,
    ) -> Result<RequestOpened, ErrorReply> {
        let mut requests = self.inner.requests.lock();
        let holder = self.holder(key)?;
        let audit = Audit {
            model: model.map(Name::as_str),
            ..Audit::of("request_opened", &holder)
        };
        let (candidates, unready) = match self.candidates(&holder, model, route) {
            Ok(found) => found,
            Err(refused) => {
                match &refused.denial {
                    Some(denial) => audit.write(Err(denial)),
                    None => audit.write_reason(Some("not_ready")),
                }
                return Err(refused);
            }
        };
        let request = requests.next;
        requests.next += 1;
        requests.open.insert(
            request,
            Request {
                session: holder.session.name_any(),
                session_uid: holder.session.uid(),
                user_uid: holder.user.uid(),
                model: model.map(|m| m.as_str().to_owned()),
                route: route.map(str::to_owned),
                started: None,
            },
        );
        Audit {
            request: Some(request),
            ..audit
        }
        .write(Ok(()));
        drop(requests);
        Ok(RequestOpened {
            request,
            session: holder.session.uid().unwrap_or_default(),
            label: holder.label,
            candidates,
            unready,
        })
    }

    /// The ready deployments the session may use, and the unready ones it could.
    fn candidates(
        &self,
        holder: &Holder,
        model: Option<&Name>,
        route: Option<&str>,
    ) -> Result<(Vec<Candidate>, Vec<String>), ErrorReply> {
        policy::within_clearance(&holder.label, &Label::new(&holder.user.spec.clearance))?;
        let engines = self.engines(|e| {
            model.is_none_or(|m| e.served == m.as_str())
                && policy::serves(&holder.label, &e.label).is_ok()
        });
        // Every engine of a served model shares its one Model, and so its routes.
        if let (Some(m), Some(route)) = (model, route)
            && let Some(served) = engines.iter().find_map(|(e, _)| {
                e.routes
                    .as_ref()
                    .filter(|routes| !routes.iter().any(|r| r == route))
            })
        {
            return Err(Denial::RouteNotServed {
                model: m.as_str().to_owned(),
                route: route.to_owned(),
                served: served.clone(),
            }
            .into());
        }
        let (ready, unready): (Vec<_>, Vec<_>) = engines
            .into_iter()
            .partition(|(_, readiness)| readiness.is_ok());
        let unready: Vec<String> = unready.into_iter().map(|(e, _)| e.name).collect();
        if let Some(m) = model
            && ready.is_empty()
        {
            if unready.is_empty() {
                return Err(Denial::NoDeploymentForLabel {
                    model: m.as_str().to_owned(),
                }
                .into());
            }
            return Err(ErrorReply {
                code: ErrorCode::NotReady,
                denial: None,
                unready,
            });
        }
        let ready = ready
            .into_iter()
            .filter_map(|(e, endpoint)| Some(Candidate::new(e, endpoint.ok()?)))
            .collect();
        Ok((ready, unready))
    }

    /// The ready engines the key's session may use for `model` now, as an open request whose
    /// engine went reads them again, without opening another or writing an audit line.
    pub fn ready_now(
        &self,
        key: &KeyHash,
        model: &Name,
        route: Option<&str>,
    ) -> Result<Vec<Candidate>, ErrorReply> {
        let holder = self.holder(key)?;
        self.candidates(&holder, Some(model), route)
            .map(|(ready, _)| ready)
    }

    /// Whether `deployment` is still one of the ready engines the key's session may use for
    /// `model`, as a request waiting for its slot checks at each change, without opening another.
    pub fn still_ready(&self, key: &KeyHash, model: &Name, deployment: &str) -> bool {
        self.ready_now(key, model, None)
            .is_ok_and(|ready| ready.iter().any(|c| c.deployment == deployment))
    }

    /// The models the key's session may use now, without opening a request.
    pub fn list_models(&self, key: &KeyHash) -> Result<ModelList, ErrorReply> {
        let holder = self.holder(key)?;
        let candidates = self
            .candidates(&holder, None, None)
            .inspect_err(|refused| {
                if let Some(denial) = &refused.denial {
                    Audit::of("models_listed", &holder).write(Err(denial));
                }
            })?;
        let models: BTreeSet<ListedModel> = candidates
            .0
            .into_iter()
            .map(|c| ListedModel {
                name: c.model,
                created: c.model_created,
            })
            .collect();
        Ok(ModelList {
            session: holder.session.uid().unwrap_or_default(),
            label: holder.label,
            models: models.into_iter().collect(),
        })
    }

    /// Re-authorizes the request, binds it to `deployment` and starts it. Returns the deployment
    /// as it authorized it, endpoint included, which may have changed since the request
    /// opened.
    pub fn dispatch(
        &self,
        key: &KeyHash,
        request: u64,
        deployment: &Name,
    ) -> Result<Candidate, ErrorReply> {
        let mut requests = self.inner.requests.lock();
        let holder = match self.holder(key) {
            Ok(holder) => holder,
            Err(reply) => {
                // Its session may have closed while it waited for a slot: refused by the identity
                // it opened under. What `holder` checks beyond `still_allowed` is a current cache.
                if let Some(open) = requests
                    .open
                    .get(&request)
                    .filter(|r| r.session == String::from(*key))
                {
                    let denial = self
                        .still_allowed(open)
                        .err()
                        .unwrap_or(Denial::WatchFailing);
                    Audit {
                        deployment: Some(deployment.as_str()),
                        ..Audit::ended("granted", request, open)
                    }
                    .write(Err(&denial));
                }
                return Err(reply);
            }
        };
        let Some(open) = requests.of(request, &holder) else {
            return Err(Denial::UnknownRequest.into());
        };
        let placed = if open.started.is_some() {
            Err(Denial::RequestNotUnstarted)
        } else {
            self.place(&holder, deployment.as_str())
                .and_then(
                    |(engine, endpoint)| match (&open.model, &open.route, &engine.routes) {
                        (Some(model), _, _) if *model != engine.served => {
                            Err(Denial::DeploymentServesOtherModel {
                                model: model.clone(),
                            })
                        }
                        (_, Some(route), Some(served)) if !served.contains(route) => {
                            Err(Denial::RouteNotServed {
                                model: engine.served.clone(),
                                route: route.clone(),
                                served: served.clone(),
                            })
                        }
                        _ => Ok((engine, endpoint)),
                    },
                )
                .inspect(|(engine, _)| {
                    open.started = Some(Started {
                        deployment: engine.name.clone(),
                        deployment_uid: engine.uid.clone(),
                        version_of: engine.version_of.clone(),
                        model: engine.model.clone(),
                        model_uid: engine.model_uid.clone(),
                        node: engine.node.clone(),
                        node_uid: engine.node_uid.clone(),
                        trust: engine.trust.clone(),
                    });
                })
        };
        let audit = Audit {
            request: Some(request),
            deployment: Some(deployment.as_str()),
            ..Audit::of("granted", &holder)
        };
        match placed {
            Ok((engine, endpoint)) => {
                Audit {
                    model: Some(&engine.served),
                    node: Some(&engine.node),
                    ..audit
                }
                .write(Ok(()));
                Ok(Candidate::new(engine, endpoint))
            }
            Err(denial) => {
                audit.write(Err(&denial));
                Err(denial.into())
            }
        }
    }

    fn place(&self, holder: &Holder, deployment: &str) -> Result<(Engine, String), Denial> {
        let clearance = Label::new(&holder.user.spec.clearance);
        policy::within_clearance(&holder.label, &clearance)?;
        let deployment = self
            .get(&self.inner.stores.deployments, deployment)
            .ok_or(Denial::UnknownDeployment)?;
        let engine = self
            .engine(&deployment)
            .map_err(|_| Denial::UnknownDeployment)?;
        policy::serves(&holder.label, &engine.label)?;
        match self.readiness(&deployment, &engine) {
            Ok(endpoint) => Ok((engine, endpoint)),
            Err(Unready::NodeNotTrusted { .. }) => {
                Err(Denial::NodeNotTrusted { node: engine.node })
            }
            Err(Unready::NodeNotFound | Unready::NodeNotReady | Unready::NodeCordoned) => {
                Err(Denial::NodeNotReady { node: engine.node })
            }
            Err(_) => Err(Denial::DeploymentNotReady {
                deployment: engine.name,
            }),
        }
    }

    /// Whether `request`'s session may still use it: the same live, unexpired session, its
    /// `User`, and its clearance, and once it has started, its Node, never deleted or created
    /// again and still carrying the host labels it started under, its `Model`, if it stands,
    /// never created again, and its deployment, if it stands, and every live later version of
    /// its engine, each serving exactly the session's label. So a deployment deleted lets its
    /// open answers finish, and a retagged engine or a host's lost label cuts them. Readiness
    /// isn't checked again, so a started stream finishes on a node that has since gone not ready
    /// or been cordoned.
    fn still_allowed(&self, request: &Request) -> Result<(), Denial> {
        let session = self
            .get(&self.inner.stores.sessions, &request.session)
            .filter(|s| s.uid() == request.session_uid && s.meta().deletion_timestamp.is_none())
            .ok_or(Denial::SessionClosed)?;
        self.unexpired(&session)?;
        let user = self.owner(&session)?;
        let label = Label::new(&session.spec.label);
        let clearance = Label::new(&user.spec.clearance);
        policy::within_clearance(&label, &clearance)?;
        let Some(started) = &request.started else {
            return Ok(());
        };
        let node = self.get(&self.inner.stores.nodes, &started.node);
        let model = self.get(&self.inner.stores.models, &started.model);
        if node.as_ref().and_then(|n| n.uid()) != started.node_uid
            || model.is_some_and(|m| m.uid() != started.model_uid)
        {
            return Err(Denial::RequestCut);
        }
        if lacking(node.as_deref(), &started.trust).is_some() {
            return Err(Denial::NodeNotTrusted {
                node: started.node.clone(),
            });
        }
        for deployment in self.inner.stores.deployments.state() {
            let Ok(engine) = self.engine(&deployment) else {
                continue;
            };
            if engine.uid == started.deployment_uid {
                policy::serves(&label, &engine.label)?;
            } else if engine.version_of == started.version_of
                && deployment.meta().deletion_timestamp.is_none()
                && policy::serves(&label, &engine.label).is_err()
            {
                return Err(Denial::RequestCut);
            }
        }
        Ok(())
    }

    /// Ends a started request opened under `key`, whose `answer` is sent or held, and returns
    /// whether its session could still use it. A completion or a failure ends a request once: the
    /// other finds it gone. Ending needs neither a live session nor a current cache.
    pub fn complete_request(
        &self,
        key: &KeyHash,
        request: u64,
        answer: Answer,
    ) -> Result<(), ErrorReply> {
        let mut requests = self.inner.requests.lock();
        let checked = match requests.open.get(&request) {
            Some(r) if r.session == String::from(*key) => match r.started {
                None => return Err(Denial::RequestNotStarted.into()),
                Some(_) => self
                    .current()
                    .map_err(|_| Denial::WatchFailing)
                    .and_then(|()| self.still_allowed(r)),
            },
            _ => return Err(Denial::UnknownRequest.into()),
        };
        if let Some(ended) = requests.open.remove(&request) {
            let delivered = answer == Answer::Sent || checked.is_ok();
            Audit {
                answer: Some(if delivered { "delivered" } else { "withheld" }),
                ..Audit::ended("request_completed", request, &ended)
            }
            .write(checked.as_ref().copied());
        }
        checked.map_err(ErrorReply::from)
    }

    /// Ends a request opened under `key` that didn't complete, started or not, without checking
    /// it again, and whatever has become of its session, with the kind of `error` its engine
    /// reported, if it reported one.
    pub fn fail_request(
        &self,
        key: &KeyHash,
        request: u64,
        error: Option<&str>,
    ) -> Result<(), ErrorReply> {
        self.end_unfinished(key, request, "request_failed", None, error)
    }

    /// Ends a request opened under `key` that the gateway refused for `code` once it had opened,
    /// as for a full engine, whatever has become of its session.
    pub fn refuse_request(
        &self,
        key: &KeyHash,
        request: u64,
        code: &'static str,
    ) -> Result<(), ErrorReply> {
        self.end_unfinished(key, request, "request_refused", Some(code), None)
    }

    fn end_unfinished(
        &self,
        key: &KeyHash,
        request: u64,
        action: &'static str,
        reason: Option<&str>,
        error: Option<&str>,
    ) -> Result<(), ErrorReply> {
        let mut requests = self.inner.requests.lock();
        if requests
            .open
            .get(&request)
            .is_none_or(|r| r.session != String::from(*key))
        {
            return Err(Denial::UnknownRequest.into());
        }
        if let Some(ended) = requests.open.remove(&request) {
            Audit {
                error,
                ..Audit::ended(action, request, &ended)
            }
            .write_reason(reason);
        }
        Ok(())
    }

    /// How many `User`s the cache holds, for the gateway's metrics, or `None` while the caches
    /// can't be decided from: export nothing then, so a restart doesn't read as a drop.
    /// Revocation is deletion, so a sharp drop is what a wrong namespace or a mistaken delete
    /// looks like; the chart's `L8sUsersDropped` alert watches `l8s_users` for one.
    pub fn users(&self) -> Option<usize> {
        self.current().ok().map(|()| self.inner.stores.users.len())
    }

    /// The engines the caches accept, by name, with the label of the keys each serves, for the
    /// gateway's metrics, or `None` while the caches can't be decided from.
    pub fn engine_labels(&self) -> Option<Vec<(String, Label)>> {
        self.current().ok()?;
        Some(
            self.engines(|_| true)
                .into_iter()
                .map(|(engine, _)| (engine.name, engine.label))
                .collect(),
        )
    }

    /// The ready Lemonade engines, by name, each with the address and port of its endpoint, for
    /// the gateway to load each ahead of its first request, or `None` while the caches can't be
    /// decided from.
    pub fn ready_engines(&self) -> Option<Vec<(String, String)>> {
        self.current().ok()?;
        Some(
            self.engines(|e| !e.replica)
                .into_iter()
                .filter_map(|(engine, ready)| Some((engine.name, ready.ok()?)))
                .collect(),
        )
    }

    /// The accepted Lemonade engines whose Service has a ready endpoint on their node, registered
    /// or not, each with that endpoint, for the gateway to ask its Lemonade which engines it has
    /// registered, or `None` while the caches can't be decided from.
    pub fn engine_endpoints(&self) -> Option<Vec<(String, String)>> {
        self.current().ok()?;
        Some(
            self.inner
                .stores
                .deployments
                .state()
                .iter()
                .filter_map(|d| {
                    let engine = self.engine(d).ok().filter(|e| !e.replica)?;
                    let endpoint = self.endpoint(d, &engine).ok()?;
                    Some((engine.name, endpoint))
                })
                .collect(),
        )
    }

    /// Records the engines each endpoint's Lemonade has registered: `None` for one that didn't
    /// say, which keeps what it last said. Endpoints left out are forgotten. A change wakes
    /// requests waiting for an engine, and updates the deployments' statuses.
    pub fn registrations(
        &self,
        answers: impl IntoIterator<Item = (String, Option<BTreeSet<String>>)>,
    ) {
        let changed = self.inner.registered.send_if_modified(|registered| {
            let next: BTreeMap<String, BTreeSet<String>> = answers
                .into_iter()
                .filter_map(|(endpoint, names)| {
                    let names = names.or_else(|| registered.get(&endpoint).cloned())?;
                    Some((endpoint, names))
                })
                .collect();
            let changed = *registered != next;
            *registered = next;
            changed
        });
        if changed {
            self.inner.updates.send_modify(|count| *count += 1);
        }
    }

    /// Records the engines each endpoint's Lemonade has loaded, by name without Lemonade's
    /// `user.`, as the gateway reads them: `None` for one that didn't say, which keeps what it last
    /// said while its pod runs, so a stopping engine's answers still count. Endpoints left out are
    /// forgotten. A change updates the deployments' statuses.
    pub fn loads(&self, answers: impl IntoIterator<Item = (String, Option<BTreeSet<String>>)>) {
        let changed = {
            self.inner.loaded.send_if_modified(|held| {
                let loaded: BTreeMap<String, BTreeSet<String>> = answers
                    .into_iter()
                    .filter_map(|(endpoint, names)| {
                        let names = names.or_else(|| {
                            self.inner
                                .lemonades
                                .borrow()
                                .contains(&endpoint)
                                .then(|| held.get(&endpoint).cloned())
                                .flatten()
                        })?;
                        Some((endpoint, names))
                    })
                    .collect();
                let changed = *held != loaded;
                *held = loaded;
                changed
            })
        };
        if changed {
            self.inner.registered.send_modify(|_| {});
            self.inner.updates.send_modify(|count| *count += 1);
        }
    }

    /// Records the endpoint, address and port, of every Lemonade pod, a stopping one's included.
    pub fn lemonade_pods(&self, endpoints: BTreeSet<String>) {
        let hosts: BTreeSet<&str> = endpoints
            .iter()
            .filter_map(|endpoint| endpoint.rsplit_once(':'))
            .map(|(host, _)| host.trim_matches(['[', ']']))
            .collect();
        self.inner.memory.send_if_modified(|memory| {
            let before = memory.len();
            memory.retain(|address, _| hosts.contains(address.as_str()));
            memory.len() != before
        });
        self.inner.refused.send_if_modified(|refused| {
            let before = refused.len();
            refused.retain(|address, _| hosts.contains(address.as_str()));
            refused.len() != before
        });
        self.inner.lemonades.send_replace(endpoints);
    }

    /// The endpoints whose Lemonade the gateway asks which engines it has registered and loaded:
    /// each engine's, and each Lemonade pod's, which may still be answering through an engine whose
    /// deployment went; `None` while the caches can't be decided from.
    pub fn lemonade_endpoints(&self) -> Option<BTreeSet<String>> {
        let mut endpoints: BTreeSet<String> = self
            .engine_endpoints()?
            .into_iter()
            .map(|(_, endpoint)| endpoint)
            .collect();
        endpoints.extend(self.inner.lemonades.borrow().iter().cloned());
        Some(endpoints)
    }

    /// Records whether the Lemonade pod at `address` has less memory than the engines `listed` in
    /// its `ConfigMap` need, or may still hold one the list dropped, whose answers run on its memory:
    /// either keeps each engine it hasn't loaded from work, as a rollback lists again one Lemonade
    /// kept registered. Returns whether it may hold one the list dropped, as it may until the
    /// gateway has read what it holds, as after the gateway starts.
    pub fn memory_short(&self, address: &str, short: bool, listed: &BTreeSet<String>) -> bool {
        let changed = self.inner.memory.send_if_modified(|memory| {
            let now = (short, listed.clone());
            if memory.get(address) == Some(&now) {
                false
            } else {
                memory.insert(address.to_owned(), now);
                true
            }
        });
        if changed {
            self.inner.registered.send_modify(|_| {});
            self.inner.updates.send_modify(|count| *count += 1);
        }
        self.draining(address, listed)
    }

    /// Records the outcome of resizing the memory request of the Lemonade pod at `address` to
    /// `wanted_mib`: `None` once the resize is done or not refused as past the Node's allocatable
    /// memory. A refusal keeps each engine it hasn't loaded from work, saying why.
    pub fn resize_refused(&self, address: &str, wanted_mib: u64, refusal: Option<MemoryRefusal>) {
        let now = refusal.map(|refusal| Refused {
            wanted_mib,
            refusal,
        });
        let changed = self.inner.refused.send_if_modified(|refused| {
            let before = refused.get(address).cloned();
            match &now {
                Some(now) => refused.insert(address.to_owned(), now.clone()),
                None => refused.remove(address),
            };
            before != now
        });
        if changed {
            self.inner.registered.send_modify(|_| {});
            self.inner.updates.send_modify(|count| *count += 1);
        }
    }

    /// Whether to ask the API server to resize the memory request of the Lemonade pod at
    /// `address`, on Node `node`, to `wanted_mib`: not while it refused that same resize, and the
    /// Node's allocatable memory is still the one the refusal names, which the Node may have
    /// changed from while the resize was in flight.
    pub fn may_resize(&self, address: &str, node: &str, wanted_mib: u64) -> bool {
        let allocatable = self
            .inner
            .stores
            .nodes
            .get(&ObjectRef::new(node))
            .and_then(|n| n.status.clone()?.allocatable?.get("memory").cloned())
            .and_then(|q| mib(&q.0));
        self.inner
            .refused
            .borrow()
            .get(address)
            .is_none_or(|refused| {
                refused.wanted_mib != wanted_mib
                    || allocatable != Some(refused.refusal.allocatable_mib)
            })
    }

    /// Whether the Lemonade pod at `address` may hold an engine `listed` doesn't name: it holds
    /// one, as the gateway last read, or the gateway hasn't read it yet.
    fn draining(&self, address: &str, listed: &BTreeSet<String>) -> bool {
        // A model's own registration, loaded by a request made to Lemonade directly, is no engine
        // the registrar drains, and Lemonade evicts it for one that needs its place.
        let models: BTreeSet<String> = self
            .inner
            .stores
            .models
            .state()
            .iter()
            .map(|model| model.spec.name.clone())
            .collect();
        let loaded = self.inner.loaded.borrow();
        let mut at = loaded
            .iter()
            .filter(|(endpoint, _)| {
                endpoint
                    .rsplit_once(':')
                    .is_some_and(|(host, _)| host.trim_matches(['[', ']']) == address)
            })
            .peekable();
        at.peek().is_none()
            || at.any(|(_, names)| {
                names
                    .iter()
                    .any(|name| !listed.contains(name) && !models.contains(name))
            })
    }

    /// Changes each time the engines Lemonade has registered change.
    pub(crate) fn registrations_changed(
        &self,
    ) -> watch::Receiver<BTreeMap<String, BTreeSet<String>>> {
        self.inner.registered.subscribe()
    }

    /// The engine Services of the Lemonade engines the caches accept, ready or not, each with the
    /// address and port of its ready endpoint if an engine of it is ready, for the gateway to relay
    /// Lemonade's own metrics from, or `None` while the caches can't be decided from.
    pub fn engine_services(&self) -> Option<BTreeMap<String, Option<String>>> {
        self.current().ok()?;
        let mut services: BTreeMap<String, Option<String>> = BTreeMap::new();
        for deployment in self.inner.stores.deployments.state() {
            let Some(engine) = self.engine(&deployment).ok().filter(|e| !e.replica) else {
                continue;
            };
            let Some(service) = deployment.spec.engine_service.as_ref() else {
                continue;
            };
            let endpoint = services.entry(service.name.clone()).or_default();
            if endpoint.is_none() {
                *endpoint = self.endpoint(&deployment, &engine).ok();
            }
        }
        Some(services)
    }

    /// How many sessions the cache holds, as `users` counts `User`s: `l8s_sessions`.
    pub fn sessions(&self) -> Option<usize> {
        self.current()
            .ok()
            .map(|()| self.inner.stores.sessions.len())
    }

    /// How long after `now`, by the wall clock and the monotonic one, control must act on
    /// something no watch reports: the earliest end of a session (its `expiresAt`, or its
    /// creation plus the maximum lifetime, if earlier), or a failing watch reaching
    /// `STALE_AFTER`, after `now`.
    pub(crate) fn next_deadline(&self, now: (Timestamp, Instant)) -> Option<Duration> {
        let expiry = self
            .inner
            .stores
            .sessions
            .state()
            .iter()
            .map(|s| s.spec.expires_at.0.min(self.latest(s)))
            .filter(|at| *at > now.0)
            .min()
            .map(|at| at.duration_since(now.0).unsigned_abs());
        let stale = self
            .inner
            .failing
            .lock()
            .values()
            .map(|since| *since + STALE_AFTER)
            .filter(|at| *at > now.1)
            .min()
            .map(|at| at - now.1);
        expiry.into_iter().chain(stale).min()
    }

    /// Whether a session ended, or a failing watch reached `STALE_AFTER`, after `from` and by
    /// `to`, each a time by the wall clock and by the monotonic one.
    pub(crate) fn passed(&self, from: (Timestamp, Instant), to: (Timestamp, Instant)) -> bool {
        let ended = self
            .inner
            .stores
            .sessions
            .state()
            .iter()
            .map(|s| s.spec.expires_at.0.min(self.latest(s)))
            .any(|at| from.0 < at && at <= to.0);
        let stale = self
            .inner
            .failing
            .lock()
            .values()
            .map(|since| *since + STALE_AFTER)
            .any(|at| from.1 < at && at <= to.1);
        ended || stale
    }

    /// Deletes every session past its end, by UID, so one created again under the same name
    /// stays. Decisions refuse them already; this reclaims them.
    pub(crate) async fn sweep(&self) {
        let now = Timestamp::now();
        let ended: Vec<(String, Option<String>)> = self
            .inner
            .stores
            .sessions
            .state()
            .iter()
            // One already being deleted waits for a finalizer, which a DELETE won't hurry.
            .filter(|s| s.meta().deletion_timestamp.is_none())
            .filter(|s| s.spec.expires_at.0.min(self.latest(s)) <= now)
            .map(|s| (s.name_any(), s.uid()))
            .collect();
        for (name, uid) in ended {
            let only_this = DeleteParams {
                preconditions: Some(Preconditions {
                    uid,
                    resource_version: None,
                }),
                ..DeleteParams::default()
            };
            match self.inner.sessions.delete(&name, &only_this).await {
                Ok(_) => {}
                // Gone, or replaced by a session of the same name.
                Err(kube::Error::Api(status)) if status.code == 404 || status.code == 409 => {}
                // The next sweep tries again; one call and one line per sweep while it fails.
                Err(error) => {
                    tracing::event!(
                        tracing::Level::WARN,
                        { error.r#type = api_failure(&error) },
                        "deleting an expired session failed"
                    );
                    return;
                }
            }
        }
    }
}

/// One audit line, `l8s.decision` on target `audit`, written before the reply. It names
/// people and sessions by UID, never by name, and carries no content: of a completed request's
/// answer, only whether it was delivered or withheld.
#[derive(Default)]
struct Audit<'a> {
    action: &'static str,
    user: Option<String>,
    session: Option<String>,
    label: Option<String>,
    request: Option<u64>,
    model: Option<&'a str>,
    deployment: Option<&'a str>,
    node: Option<&'a str>,
    tool: Option<&'a str>,
    answer: Option<&'static str>,
    /// The kind of error the engine reported, for a request that failed.
    error: Option<&'a str>,
}

impl<'a> Audit<'a> {
    fn new(action: &'static str) -> Self {
        Self {
            action,
            ..Self::default()
        }
    }

    fn of(action: &'static str, holder: &Holder) -> Self {
        Self {
            user: holder.user.uid(),
            session: holder.session.uid(),
            label: Some(holder.label.to_string()),
            ..Self::new(action)
        }
    }

    /// The end of request `id`, by the UIDs it stored, whatever has become of its session.
    fn ended(action: &'static str, id: u64, ended: &'a Request) -> Self {
        Self {
            user: ended.user_uid.clone(),
            session: ended.session_uid.clone(),
            request: Some(id),
            deployment: ended.started.as_ref().map(|s| s.deployment.as_str()),
            ..Self::new(action)
        }
    }

    fn write(self, outcome: Result<(), &Denial>) {
        self.write_reason(outcome.err().map(Denial::reason));
    }

    /// Writes the line, forbidden for `reason` if there is one.
    fn write_reason(self, reason: Option<&str>) {
        tracing::event!(
            target: "audit",
            tracing::Level::INFO,
            {
                event.name = "l8s.decision",
                l8s.action = self.action,
                l8s.decision = if reason.is_none() { "allow" } else { "forbid" },
                l8s.reason = reason,
                user.id = self.user,
                gen_ai.conversation.id = self.session,
                l8s.label = self.label,
                l8s.request = self.request,
                gen_ai.request.model = self.model,
                l8s.deployment = self.deployment,
                k8s.node.name = self.node,
                gen_ai.tool.name = self.tool,
                l8s.answer = self.answer,
                error.type = self.error,
            }
        );
    }
}

#[cfg(all(test, not(feature = "shuttle")))]
mod tests {
    use std::time::Duration;

    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
    use k8s_openapi::jiff::{SignedDuration, Timestamp};
    use kube::runtime::reflector;
    use kube::runtime::watcher;
    use kube::{Api, Client, Config};
    use tokio::time::Instant;

    use super::{Control, STALE_AFTER, Stores};
    use crate::crd::{Session, SessionSpec, User};

    #[tokio::test(start_paused = true)]
    async fn every_task_waiting_for_the_caches_wakes_once_the_last_lists() {
        let (users, mut users_writer) = reflector::store();
        let (sessions, mut sessions_writer) = reflector::store();
        let (models, mut models_writer) = reflector::store();
        let (deployments, mut deployments_writer) = reflector::store();
        let (nodes, mut nodes_writer) = reflector::store();
        let (endpoint_slices, mut slices_writer) = reflector::store();
        let (tools, mut tools_writer) = reflector::store();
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
            Api::namespaced(client, "lemonade"),
            "lemonade",
            Duration::from_secs(3600),
        );
        let waiting: Vec<_> = (0..3)
            .map(|_| {
                tokio::spawn({
                    let control = control.clone();
                    async move { control.synced().await }
                })
            })
            .collect();
        users_writer.apply_watcher_event(&watcher::Event::InitDone);
        sessions_writer.apply_watcher_event(&watcher::Event::InitDone);
        models_writer.apply_watcher_event(&watcher::Event::InitDone);
        deployments_writer.apply_watcher_event(&watcher::Event::InitDone);
        nodes_writer.apply_watcher_event(&watcher::Event::InitDone);
        slices_writer.apply_watcher_event(&watcher::Event::InitDone);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(
            waiting.iter().all(|task| !task.is_finished()),
            "one cache hasn't listed"
        );

        tools_writer.apply_watcher_event(&watcher::Event::InitDone);
        for (i, task) in waiting.into_iter().enumerate() {
            tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .unwrap_or_else(|_| panic!("waiter {i} wasn't woken"))
                .unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn control_wakes_for_the_next_expiry_and_for_a_watch_reaching_stale_after() {
        let (sessions, mut sessions_writer) = reflector::store();
        let client = Client::try_from(Config::new("http://127.0.0.1:1".parse().unwrap())).unwrap();
        let control = Control::new(
            Stores {
                users: reflector::store().0,
                sessions,
                models: reflector::store().0,
                deployments: reflector::store().0,
                nodes: reflector::store().0,
                endpoint_slices: reflector::store().0,
                tools: reflector::store().0,
            },
            Api::namespaced(client, "lemonade"),
            "lemonade",
            Duration::from_secs(3600),
        );
        assert_eq!(
            control.next_deadline((Timestamp::now(), Instant::now())),
            None
        );

        sessions_writer.apply_watcher_event(&watcher::Event::Apply(Session {
            metadata: ObjectMeta {
                name: Some("key".to_owned()),
                namespace: Some("lemonade".to_owned()),
                ..ObjectMeta::default()
            },
            spec: SessionSpec {
                label: Vec::new(),
                expires_at: Time(Timestamp::now() + SignedDuration::from_mins(10)),
            },
        }));
        let expiry = control
            .next_deadline((Timestamp::now(), Instant::now()))
            .unwrap();
        assert!(expiry > Duration::from_secs(590) && expiry <= Duration::from_secs(600));

        sessions_writer.apply_watcher_event(&watcher::Event::Apply(Session {
            metadata: ObjectMeta {
                name: Some("key".to_owned()),
                namespace: Some("lemonade".to_owned()),
                creation_timestamp: Some(Time(Timestamp::now() - SignedDuration::from_mins(55))),
                ..ObjectMeta::default()
            },
            spec: SessionSpec {
                label: Vec::new(),
                expires_at: Time(Timestamp::now() + SignedDuration::from_hours(2)),
            },
        }));
        let capped = control
            .next_deadline((Timestamp::now(), Instant::now()))
            .unwrap();
        assert!(
            capped > Duration::from_secs(290) && capped <= Duration::from_secs(300),
            "a session ends at its creation plus the maximum, if that's before its expiry"
        );

        control.observe::<User>(&Err(watcher::Error::NoResourceVersion));
        control.answered("User");
        assert_eq!(
            control.next_deadline((Timestamp::now(), Instant::now())),
            Some(STALE_AFTER),
            "an answered round-trip doesn't clear a failed watch"
        );
        tokio::time::advance(STALE_AFTER).await;
        assert!(
            control
                .next_deadline((Timestamp::now(), Instant::now()))
                .unwrap()
                > STALE_AFTER,
            "a watch already past STALE_AFTER sets no deadline"
        );

        // What a wake-up acts on, whatever woke it: deadlines between the last one and now.
        let wall = Timestamp::now();
        let failed = Instant::now() - STALE_AFTER;
        let four = wall + SignedDuration::from_mins(4);
        let six = wall + SignedDuration::from_mins(6);
        assert!(!control.passed((wall, failed), (four, failed)));
        assert!(control.passed((wall, failed), (six, failed)));
        assert!(control.passed((wall, failed), (wall, failed + STALE_AFTER)));
        assert!(!control.passed(
            (wall, failed + STALE_AFTER),
            (wall, failed + STALE_AFTER * 2)
        ));
    }
}

#[cfg(all(test, feature = "shuttle"))]
mod schedules;
