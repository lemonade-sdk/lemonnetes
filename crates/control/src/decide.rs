//! Control's decisions, from the facts its caches hold: whose key it is, which engines a session
//! may use and which are ready, each request from its opening to its end, and each
//! `ModelDeployment`'s conditions.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::Arc;

use k8s_openapi::api::core::v1::Node;
use k8s_openapi::api::discovery::v1::{Endpoint, EndpointSlice};
use k8s_openapi::jiff::Timestamp;
use kube::{Resource, ResourceExt};

use crate::call::{
    Answer, Candidate, ErrorCode, ErrorReply, KeyHolder, ListedModel, ModelList, RequestOpened, ThinkingSwitch,
};
use crate::crd::{
    Class, ENGINE_LABEL, EngineKind, HOST_KIND_LABEL, ModelDeployment, Session, TAG_LABEL_PREFIX, Thinking, User,
};
use crate::facts::{Control, SERVICE_SLICES};
use crate::policy::{self, Denial, Label};
use crate::wire::{KeyHash, Name, TraceId};

mod tools;

pub use tools::{TAGS_HEADER, ToolCall};

/// The conditions control writes into a `ModelDeployment`'s status, and of them, `Ready` into a
/// `Tool`'s.
pub(crate) const CONDITION_TYPES: [&str; 2] = ["Accepted", "Ready"];

#[derive(Default)]
pub(crate) struct Requests {
    next: u64,
    open: BTreeMap<u64, Request>,
}

impl Requests {
    /// `request`, if `holder`'s session owns it as the same object it was opened under: a
    /// gateway acts only on requests of sessions whose keys pass through it.
    fn of(&mut self, request: u64, holder: &Holder) -> Option<&mut Request> {
        self.open
            .get_mut(&request)
            .filter(|r| r.session == holder.session.name_any() && r.session_uid == holder.session.uid())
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
    trace_id: TraceId,
}

/// What a started request runs on: its Node, and its deployment, by UID and by the engine it is a
/// version of.
struct Started {
    deployment: String,
    deployment_uid: Option<String>,
    version_of: String,
    model: String,
    trusted_for: Label,
    node: String,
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
    model_created: Option<Timestamp>,
    served: String,
    /// The one label it serves: its `trustedFor` within its `Model`'s `approvedFor`.
    label: Label,
    model: String,
    trusted_for: Label,
    node: String,
    node_seen: Option<Arc<Node>>,
    /// The engine this deployment is a version of: its `ENGINE_LABEL` label, else its name.
    version_of: String,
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

/// Whether `endpoint` is ready: unset means ready, as kube-proxy reads it.
fn endpoint_ready(endpoint: &Endpoint) -> bool {
    endpoint.conditions.as_ref().and_then(|c| c.ready) != Some(false)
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

    /// The model name its server takes: a replica's, the model's own; a Lemonade engine's, the
    /// name Lemonade registered the engine under.
    pub fn served_as(&self) -> String {
        if self.replica {
            self.model.clone()
        } else {
            format!("user.{}", self.deployment)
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
    NodeNotTrusted { label: String },
    NodeNotReady,
    NodeCordoned,
    NoEndpointSlices { service: String },
    EndpointNotReady { service: String },
    EndpointOnOtherNode { service: String },
    EndpointWithoutPort { service: String },
    NotRegistered { endpoint: String },
    WaitingForMemory { endpoint: String, deferred: Option<String> },
    ResizeRefused { endpoint: String, why: String },
    Unlisted { endpoint: String },
}

impl Control {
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
        Ok(Holder { session, user, label })
    }

    /// Whether `session` is before its `expirationTime`, and that within the maximum lifetime from
    /// its creation, whatever created it.
    fn unexpired(&self, session: &Session) -> Result<(), Denial> {
        let expires_at = session.spec.expiration_time.0;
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
    pub(crate) fn latest(&self, session: &Session) -> Timestamp {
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
            .filter(|u| u.uid().as_ref() == Some(&owner.uid) && u.meta().deletion_timestamp.is_none())
            .ok_or(Denial::UserRevoked)
    }

    /// The deployment's engine, unless its `Model` is missing or an older `Model` is served
    /// under the same name.
    fn engine(&self, deployment: &ModelDeployment) -> Result<Engine, Unaccepted> {
        let spec = &deployment.spec;
        let model = self
            .get(&self.inner.stores.models, &spec.model_name)
            .ok_or(Unaccepted::ModelNotFound)?;
        let older = self.inner.stores.models.find(|other| {
            other.spec.name == model.spec.name
                && (other.creation_timestamp(), other.name_any()) < (model.creation_timestamp(), model.name_any())
        });
        if older.is_some() {
            return Err(Unaccepted::DuplicateModelName {
                served: model.spec.name.clone(),
            });
        }
        let node_seen = self.get(&self.inner.stores.nodes, &spec.node_name);
        let label = Label::new(&spec.trusted_for).meet(&Label::new(&model.spec.approved_for));
        let trust = spec
            .host_kind
            .iter()
            .flat_map(|kind| {
                std::iter::once((HOST_KIND_LABEL.to_owned(), kind.clone())).chain(
                    label
                        .tags()
                        .map(|tag| (format!("{TAG_LABEL_PREFIX}{tag}"), "true".to_owned())),
                )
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
            model_created: model.creation_timestamp().map(|t| t.0),
            served: model.spec.name.clone(),
            label,
            model: spec.model_name.clone(),
            trusted_for: Label::new(&spec.trusted_for),
            node: spec.node_name.clone(),
            node_seen,
            version_of: deployment
                .labels()
                .get(ENGINE_LABEL)
                .cloned()
                .unwrap_or_else(|| deployment.name_any()),
            trust,
            thinking,
            replica: model.spec.engine == EngineKind::Replica,
            routes: model.spec.routes.clone(),
            slots: spec.slots.and_then(|s| usize::try_from(s).ok()),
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
            .parse::<SocketAddr>()
            .map_or_else(|_| String::new(), |a| a.ip().to_string());
        let host = host.as_str();
        let lemonades = self.inner.lemonades.borrow();
        // Lemonade's registrar registers a new engine only once its pod has the memory, which a
        // refused resize never gives it.
        let refused = lemonades.refused.get(host).cloned();
        let deferred = lemonades.deferred.get(host).cloned();
        let registered = lemonades
            .registered
            .get(&endpoint)
            .is_some_and(|names| names.contains(&engine.name));
        if !registered {
            return Err(match (refused, deferred) {
                (Some(why), _) => Unready::ResizeRefused { endpoint, why },
                (None, Some(why)) => Unready::WaitingForMemory {
                    endpoint,
                    deferred: Some(why),
                },
                (None, None) => Unready::NotRegistered { endpoint },
            });
        }
        // Lemonade keeps a removed engine's registration, so one added back, as by a rollback, is
        // registered at once; until its pod has the memory its engines need, only an engine already
        // loaded takes work, and the gateway loads no other.
        // Read with the loads as they are now, so a hold ends as soon as the gateway reads that the
        // engines its list dropped have unloaded.
        let held = match lemonades.memory.get(host) {
            // An engine its Lemonade's list dropped, whose deployment an upgrade hasn't yet deleted,
            // takes no work, and so the gateway loads it no more while the registrar unloads it.
            Some((_, listed)) if !listed.contains(&engine.name) => {
                return Err(Unready::Unlisted { endpoint });
            }
            Some((short, listed)) => *short || self.draining(&lemonades, host, listed),
            None => false,
        };
        let loaded = lemonades
            .loaded
            .get(&endpoint)
            .is_some_and(|names| names.contains(&engine.name));
        if held && !loaded {
            return Err(match refused {
                Some(why) => Unready::ResizeRefused { endpoint, why },
                None => Unready::WaitingForMemory { endpoint, deferred },
            });
        }
        Ok(endpoint)
    }

    /// The engine's address and port, from a ready endpoint of its Service on its node.
    fn endpoint(&self, deployment: &ModelDeployment, engine: &Engine) -> Result<String, Unready> {
        let spec = &deployment.spec;
        let node = engine.node_seen.as_ref().ok_or(Unready::NodeNotFound)?;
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
        let service = spec.engine_service_name.clone();
        let slices = self.slices(&service);
        if slices.is_empty() {
            return Err(Unready::NoEndpointSlices { service });
        }
        let ready: Vec<(Option<&str>, Option<&String>, Option<i32>)> = slices
            .iter()
            .flat_map(|s| {
                let port = s
                    .ports
                    .iter()
                    .flatten()
                    .find(|p| p.name.as_deref() == Some("http"))
                    .and_then(|p| p.port);
                s.endpoints
                    .iter()
                    .flatten()
                    .filter(|e| endpoint_ready(e))
                    .map(move |e| (e.node_name.as_deref(), e.addresses.first(), port))
            })
            .collect();
        // A pod that turned ready on another node before control saw it could be anything there.
        if ready.is_empty() {
            Err(Unready::EndpointNotReady { service })
        } else if ready.iter().any(|(on, ..)| *on != Some(spec.node_name.as_str())) {
            Err(Unready::EndpointOnOtherNode { service })
        } else {
            ready
                .into_iter()
                .filter_map(|(_, address, port)| Some(SocketAddr::new(address?.parse().ok()?, port?.try_into().ok()?)))
                .min()
                .map(|endpoint| endpoint.to_string())
                .ok_or(Unready::EndpointWithoutPort { service })
        }
    }

    /// The `EndpointSlices` of Service `service`, whoever keeps them.
    fn slices(&self, service: &str) -> Vec<Arc<EndpointSlice>> {
        self.inner
            .stores
            .endpoint_slices
            .state_filter(|slice| slice.labels().get(SERVICE_SLICES).is_some_and(|s| s == service))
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
    pub fn conditions(&self, deployment: &ModelDeployment) -> [(&'static str, bool, &'static str, String); 2] {
        let [accepted, ready] = CONDITION_TYPES;
        let engine = match self.engine(deployment) {
            Ok(engine) => engine,
            Err(unaccepted) => {
                let (reason, message) = match unaccepted {
                    Unaccepted::ModelNotFound => (
                        "ModelNotFound",
                        "spec.modelName names no Model in this namespace".to_owned(),
                    ),
                    Unaccepted::DuplicateModelName { served } => (
                        "DuplicateModelName",
                        format!("an older Model is already served as {served}"),
                    ),
                };
                return [
                    (accepted, false, reason, message),
                    (ready, false, "NotAccepted", String::new()),
                ];
            }
        };
        let serves = if engine.label == Label::public() {
            "serves public sessions only".to_owned()
        } else {
            format!("serves only sessions labeled {}", engine.label)
        };
        let node = &deployment.spec.node_name;
        let (status, reason, message) = match self.readiness(deployment, &engine) {
            Ok(_) => (true, "EngineReady", String::new()),
            Err(Unready::NodeNotFound) => (false, "NodeNotFound", format!("no Node {node}")),
            Err(Unready::NodeNotTrusted { label }) => {
                (false, "NodeNotTrusted", format!("Node {node} isn't labeled {label}"))
            }
            Err(Unready::NodeNotReady) => (false, "NodeNotReady", format!("Node {node} isn't Ready")),
            Err(Unready::NodeCordoned) => (false, "NodeCordoned", format!("Node {node} is cordoned")),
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
                format!("Service {service}'s ready endpoints have no address, or no port named http"),
            ),
            Err(Unready::WaitingForMemory {
                endpoint,
                deferred: None,
            }) => (
                false,
                "WaitingForMemory",
                format!(
                    "the Lemonade at {endpoint} is waiting for its new memory, or for a removed engine's answers to finish"
                ),
            ),
            Err(Unready::WaitingForMemory {
                endpoint,
                deferred: Some(why),
            }) => (
                false,
                "WaitingForMemory",
                format!(
                    "the kubelet deferred the memory the Lemonade at {endpoint} needs for its engines, so control asked for its current memory again rather than hold {node}'s memory from other pods, and starts none it hasn't loaded; it asks again every 30 s: free memory on {node}, or serve fewer engines there. The kubelet said: {why}"
                ),
            ),
            Err(Unready::ResizeRefused { endpoint, why }) => (
                false,
                "ResizeRefused",
                format!(
                    "Kubernetes refused the Lemonade at {endpoint} the memory its engines need, so it starts none it hasn't loaded: serve fewer engines on {node}, give them a smaller ctxSize, or lower engineParallel. It said: {why}"
                ),
            ),
            Err(Unready::Unlisted { endpoint }) => (
                false,
                "Unlisted",
                format!("an upgrade is changing or removing it at {endpoint}, so it takes no new work"),
            ),
            Err(Unready::NotRegistered { endpoint }) => (
                false,
                "NotRegistered",
                format!(
                    "the Lemonade at {endpoint} hasn't registered it: its pod's register container logs say why, such as its model's files not matching their pins"
                ),
            ),
        };
        [(accepted, true, "Applied", serves), (ready, status, reason, message)]
    }

    /// Whether `key` holds a live session whose `User` still exists, and who holds it; decides
    /// nothing else.
    pub fn check_key(&self, key: &KeyHash) -> Result<KeyHolder, ErrorReply> {
        self.holder(key).map(|holder| KeyHolder {
            user: holder.user.uid().unwrap_or_default(),
            label: holder.label,
            class: holder.session.spec.class,
        })
    }

    /// Records that a request under `key` was refused with `code` before it opened, as for its
    /// body, its fields, or the gateway's budget, so the audit log names whose request it was.
    pub fn refused_before_open(&self, key: &KeyHash, trace_id: TraceId, code: &'static str) {
        if let Ok(holder) = self.holder(key) {
            Audit::of("request_refused", &holder, trace_id).write_reason(Some(code));
        }
    }

    /// Arrival-time authorization, before any prompt leaves the gateway: the request starts
    /// unbound, with the deployments it may run on. An explicit model with none is refused (no
    /// substitution); automatic routing (`model: None`) with none returns empty candidates. With
    /// `route`, a path, a model whose engines don't serve it is refused.
    pub fn open_request(
        &self,
        key: &KeyHash,
        trace_id: TraceId,
        model: Option<&Name>,
        route: Option<&str>,
        class: Class,
    ) -> Result<RequestOpened, ErrorReply> {
        let mut requests = self.inner.requests.lock();
        let holder = self.holder(key)?;
        let audit = Audit {
            model: model.map(Name::as_str),
            class: Some(class.as_str()),
            ..Audit::of("request_opened", &holder, trace_id)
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
                trace_id,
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
            model.is_none_or(|m| e.served == m.as_str()) && policy::serves(&holder.label, &e.label).is_ok()
        });
        // Every engine of a served model shares its one Model, and so its routes.
        if let (Some(m), Some(route)) = (model, route)
            && let Some(served) = engines
                .iter()
                .find_map(|(e, _)| e.routes.as_ref().filter(|routes| !routes.iter().any(|r| r == route)))
        {
            return Err(Denial::RouteNotServed {
                model: m.as_str().to_owned(),
                route: route.to_owned(),
                served: served.clone(),
            }
            .into());
        }
        let (ready, unready): (Vec<_>, Vec<_>) = engines.into_iter().partition(|(_, readiness)| readiness.is_ok());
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
    pub fn ready_now(&self, key: &KeyHash, model: &Name, route: Option<&str>) -> Result<Vec<Candidate>, ErrorReply> {
        let holder = self.holder(key)?;
        self.candidates(&holder, Some(model), route).map(|(ready, _)| ready)
    }

    /// The models the key's session may use now, without opening a request.
    pub fn list_models(&self, key: &KeyHash, trace_id: TraceId) -> Result<ModelList, ErrorReply> {
        let holder = self.holder(key)?;
        let candidates = self.candidates(&holder, None, None).inspect_err(|refused| {
            if let Some(denial) = &refused.denial {
                Audit::of("models_listed", &holder, trace_id).write(Err(denial));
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
    /// opened. Refused for anything but `Denial::engine_unavailable`, an unstarted request ends
    /// with that refusal.
    pub fn dispatch(&self, key: &KeyHash, request: u64, deployment: &Name) -> Result<Candidate, ErrorReply> {
        let mut requests = self.inner.requests.lock();
        let holder = match self.holder(key) {
            Ok(holder) => holder,
            Err(reply) => {
                // Its session may have closed while it waited for a slot: refused, and so ended, by
                // the identity it opened under. What `holder` checks beyond `still_allowed` is a
                // current cache.
                if requests
                    .open
                    .get(&request)
                    .is_some_and(|r| r.session == String::from(*key))
                    && let Some(open) = requests.open.remove(&request)
                {
                    let denial = self.still_allowed(&open).err().unwrap_or(Denial::WatchFailing);
                    Audit {
                        deployment: Some(deployment.as_str()),
                        ..Audit::ended("granted", request, &open)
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
                .and_then(|(engine, endpoint)| match (&open.model, &open.route, &engine.routes) {
                    (Some(model), _, _) if *model != engine.served => {
                        Err(Denial::DeploymentServesOtherModel { model: model.clone() })
                    }
                    (_, Some(route), Some(served)) if !served.contains(route) => Err(Denial::RouteNotServed {
                        model: engine.served.clone(),
                        route: route.clone(),
                        served: served.clone(),
                    }),
                    _ => Ok((engine, endpoint)),
                })
                .inspect(|(engine, _)| {
                    open.started = Some(Started {
                        deployment: engine.name.clone(),
                        deployment_uid: engine.uid.clone(),
                        version_of: engine.version_of.clone(),
                        model: engine.model.clone(),
                        trusted_for: engine.trusted_for.clone(),
                        node: engine.node.clone(),
                        trust: engine.trust.clone(),
                    });
                })
        };
        let audit = Audit {
            request: Some(request),
            deployment: Some(deployment.as_str()),
            ..Audit::of("granted", &holder, open.trace_id)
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
                // A second dispatch leaves the started request running.
                if !denial.engine_unavailable() && denial != Denial::RequestNotUnstarted {
                    requests.open.remove(&request);
                }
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
        let engine = self.engine(&deployment).map_err(|_| Denial::UnknownDeployment)?;
        policy::serves(&holder.label, &engine.label)?;
        match self.readiness(&deployment, &engine) {
            Ok(endpoint) => Ok((engine, endpoint)),
            Err(Unready::NodeNotTrusted { .. }) => Err(Denial::NodeNotTrusted { node: engine.node }),
            Err(Unready::NodeNotFound | Unready::NodeNotReady | Unready::NodeCordoned) => {
                Err(Denial::NodeNotReady { node: engine.node })
            }
            Err(_) => Err(Denial::DeploymentNotReady {
                deployment: engine.name,
            }),
        }
    }

    /// Whether `request`'s session may still use it: the same live, unexpired session, its
    /// `User`, and its clearance, and once it has started, its Node still carrying the host labels
    /// it started under, the `trustedFor` it started with within the approvals of the `Model` of
    /// its name now, if one stands, and its deployment, if it stands, and every live later version
    /// of its engine, each serving exactly the session's label. So a deployment deleted lets its
    /// open answers finish, and a retagged engine, a Model made again whose approvals change its
    /// label, or a host's lost label cuts them. Readiness isn't checked again, so a started stream
    /// finishes on a node that has since gone not ready or been cordoned.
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
        if lacking(node.as_deref(), &started.trust).is_some() {
            return Err(Denial::NodeNotTrusted {
                node: started.node.clone(),
            });
        }
        if let Some(model) = self.get(&self.inner.stores.models, &started.model) {
            let now = started.trusted_for.meet(&Label::new(&model.spec.approved_for));
            policy::serves(&label, &now)?;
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
    pub fn complete_request(&self, key: &KeyHash, request: u64, answer: Answer) -> Result<(), ErrorReply> {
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

    /// Takes a started request opened under `key` off its engine, which failed before it answered, so
    /// it can be dispatched again, checked anew.
    pub fn requeue_request(&self, key: &KeyHash, request: u64) -> Result<(), ErrorReply> {
        let mut requests = self.inner.requests.lock();
        let open = requests
            .open
            .get_mut(&request)
            .filter(|r| r.session == String::from(*key))
            .ok_or(Denial::UnknownRequest)?;
        if open.started.is_none() {
            return Err(Denial::RequestNotStarted.into());
        }
        Audit::ended("request_requeued", request, open).write(Ok(()));
        open.started = None;
        Ok(())
    }

    /// Ends a request opened under `key` that didn't complete, started or not, without checking
    /// it again, and whatever has become of its session, with the kind of `error` its engine
    /// reported, if it reported one.
    pub fn fail_request(&self, key: &KeyHash, request: u64, error: Option<&str>) -> Result<(), ErrorReply> {
        self.end_unfinished(key, request, "request_failed", None, error)
    }

    /// Ends a request opened under `key` that the gateway refused for `code` once it had opened,
    /// as for a full engine, whatever has become of its session.
    pub fn refuse_request(&self, key: &KeyHash, request: u64, code: &'static str) -> Result<(), ErrorReply> {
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

    /// The engines the caches accept, by name, with the label of the keys each serves and the
    /// slots it says it has, as a replica does, for the gateway's metrics, or `None` while the
    /// caches can't be decided from.
    pub fn engine_labels(&self) -> Option<Vec<(String, Label, Option<usize>)>> {
        self.current().ok()?;
        Some(
            self.engines(|_| true)
                .into_iter()
                .map(|(engine, _)| (engine.name, engine.label, engine.slots))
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

    /// The engine Services of the Lemonade engines the caches accept, ready or not, each with the address
    /// and port of its ready endpoint if an engine of it is ready, for the gateway to relay
    /// Lemonade's own metrics from, or `None` while the caches can't be decided from.
    pub fn engine_services(&self) -> Option<BTreeMap<String, Option<String>>> {
        self.current().ok()?;
        let mut services: BTreeMap<String, Option<String>> = BTreeMap::new();
        for deployment in self.inner.stores.deployments.state() {
            let Some(engine) = self.engine(&deployment).ok().filter(|e| !e.replica) else {
                continue;
            };
            let endpoint = services.entry(deployment.spec.engine_service_name.clone()).or_default();
            if endpoint.is_none() {
                *endpoint = self.endpoint(&deployment, &engine).ok();
            }
        }
        Some(services)
    }

    /// How many sessions the cache holds, as `users` counts `User`s: `l8s_sessions`.
    pub fn sessions(&self) -> Option<usize> {
        self.current().ok().map(|()| self.inner.stores.sessions.len())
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
    /// The class the request is served as.
    class: Option<&'static str>,
    deployment: Option<&'a str>,
    node: Option<&'a str>,
    tool: Option<&'a str>,
    /// A tool call's MCP session, by the hash of its ID.
    mcp_session: Option<&'a str>,
    /// A tool call's JSON-RPC id.
    jsonrpc_request: Option<&'a str>,
    answer: Option<&'static str>,
    /// The kind of error the engine reported, for a request that failed.
    error: Option<&'a str>,
    trace_id: Option<TraceId>,
}

impl<'a> Audit<'a> {
    fn new(action: &'static str, trace_id: TraceId) -> Self {
        Self {
            action,
            trace_id: Some(trace_id),
            ..Self::default()
        }
    }

    fn of(action: &'static str, holder: &Holder, trace_id: TraceId) -> Self {
        Self {
            user: holder.user.uid(),
            session: holder.session.uid(),
            label: Some(holder.label.to_string()),
            ..Self::new(action, trace_id)
        }
    }

    /// The end of request `id`, by the UIDs it stored, whatever has become of its session.
    fn ended(action: &'static str, id: u64, ended: &'a Request) -> Self {
        Self {
            user: ended.user_uid.clone(),
            session: ended.session_uid.clone(),
            request: Some(id),
            deployment: ended.started.as_ref().map(|s| s.deployment.as_str()),
            ..Self::new(action, ended.trace_id)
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
                l8s.class = self.class,
                l8s.deployment = self.deployment,
                k8s.node.name = self.node,
                gen_ai.tool.name = self.tool,
                mcp.session.id = self.mcp_session,
                jsonrpc.request.id = self.jsonrpc_request,
                l8s.answer = self.answer,
                error.type = self.error,
                trace_id = self.trace_id.map(tracing::field::display),
            }
        );
    }
}
