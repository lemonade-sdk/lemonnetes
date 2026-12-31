//! Control's writes: each `ModelDeployment`'s and `Tool`'s conditions, through kube
//! `Controller`s; agentgateway's configuration; the sweep of ended sessions; and the Lemonade
//! pods' tender.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc;
use futures::{Stream, StreamExt, future};
use k8s_openapi::api::core::v1::{ConfigMap, Node, Pod};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use k8s_openapi::jiff::Timestamp;
use kube::api::{ApiResource, DeleteParams, DynamicObject, Patch, PatchParams, Preconditions};
use kube::core::GroupVersionKind;
use kube::core::object::HasStatus;
use kube::runtime::controller::{self, Action, Controller};
use kube::runtime::events::{Event, EventType, Recorder, Reporter};
use kube::runtime::reflector::Store;
use kube::runtime::{WatchStreamExt, reflector, watcher};
use kube::{Api, Client, Config, Resource, ResourceExt};
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;

use crate::crd::{Model, ModelDeployment, ResourceStatus, Session, Tool, User};
use crate::decide::CONDITION_TYPES;
use crate::facts::{Control, SERVICE_SLICES, Stores, Writes, api_failure, mirror, watch_failure};
use crate::sandbox;

pub(crate) mod lemonades;

const FIELD_MANAGER: &str = "l8s-control";
/// How long after a failed status write control writes it again, and how often it applies
/// agentgateway's configuration again.
const RETRY: Duration = Duration::from_secs(30);
/// The server-side timeout of each watch call: kube's watcher takes a connection that stays
/// silent 5 s past it for dead.
const WATCH_TIMEOUT_SECS: u32 = 20;
/// How long any call waits for the API server to answer: past a healthy watch's silences, so it
/// catches only a dead connection, such as one under a list.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// How often control deletes ended sessions.
const SWEEP_INTERVAL: Duration = Duration::from_secs(10);
/// The gateway's pods, by the labels the chart gives them, and the label that names their release.
const GATEWAYS: &str = "app.kubernetes.io/name=l8s,app.kubernetes.io/component=gateway";
const INSTANCE: &str = "app.kubernetes.io/instance";
/// The reasons that need an admin's action, which control also reports as a Warning Event when a
/// condition turns to one.
const NEEDS_ACTION: [&str; 8] = [
    "ModelNotFound",
    "DuplicateModelName",
    "NodeNotFound",
    "NodeNotTrusted",
    "EndpointOnOtherNode",
    "EndpointWithoutPort",
    "ResizeRefused",
    "NotRegistered",
];

/// Sweeps every `SWEEP_INTERVAL` once control's caches have synced and its writers run, one sweep
/// at a time, until they stop.
async fn sweeps(control: Control) {
    control.synced().await;
    if !control.writing().await {
        return;
    }
    let mut every = tokio::time::interval(SWEEP_INTERVAL);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut stopped = pin!(control.until_stopped());
    loop {
        tokio::select! {
            _ = every.tick() => control.sweep().await,
            () = &mut stopped => return,
        }
    }
}

/// Holds control's writers while a gateway pod of its release older than `own` may still write,
/// and lets them run while none may; ends once they stop.
async fn while_older<S>(changes: S, store: Store<Pod>, own: String, control: Control)
where
    S: Stream<Item = watcher::Result<watcher::Event<Pod>>>,
{
    let mut changes = pin!(changes);
    while let Some(event) = changes.next().await {
        if matches!(event, Ok(watcher::Event::InitDone)) {
            break;
        }
    }
    let mut stopped = pin!(control.until_stopped());
    loop {
        let now = Timestamp::now();
        let older = older(&store.state(), &own, now);
        // Pods created in the same second sort by name, so one already writing may meet an older
        // one: it holds again.
        let next = if older.is_empty() { Writes::Live } else { Writes::Held };
        control.inner.writes.send_if_modified(|writes| {
            let changes = *writes != Writes::Stopped && *writes != next;
            if changes {
                *writes = next;
            }
            changes
        });
        let wake = older
            .into_iter()
            .flatten()
            .min()
            .map(|at| Duration::try_from(at.duration_since(now)).unwrap_or_default());
        tokio::select! {
            _ = changes.next() => {}
            () = tokio::time::sleep(wake.unwrap_or_default()), if wake.is_some() => {}
            () = &mut stopped => return,
        }
    }
}

/// The gateway pods of `own`'s release older than it, by `creationTimestamp` and then name, that
/// may still write: each one not yet stopped, with when its deletion's grace runs out, if it's
/// being deleted. None without `own` among `pods`.
fn older(pods: &[Arc<Pod>], own: &str, now: Timestamp) -> Vec<Option<Timestamp>> {
    let Some(me) = pods.iter().find(|pod| pod.name_any() == own) else {
        return Vec::new();
    };
    let age = |pod: &Pod| (pod.creation_timestamp().map(|t| t.0), pod.name_any());
    pods.iter()
        .filter(|pod| pod.labels().get(INSTANCE) == me.labels().get(INSTANCE))
        .filter(|pod| age(pod) < age(me))
        .filter(|pod| {
            let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref());
            !matches!(phase, Some("Succeeded" | "Failed"))
        })
        .map(|pod| pod.metadata.deletion_timestamp.as_ref().map(|t| t.0))
        .filter(|deadline| deadline.is_none_or(|at| at > now))
        .collect()
}

/// Sends on `trigger` each time what control read of the Lemonade pods changes.
async fn lemonades_read(control: Control, mut trigger: mpsc::Sender<()>) {
    let mut changes = control.lemonades_changed();
    while changes.changed().await.is_ok() {
        // A full channel already holds a pending run of what it triggers.
        let _ = trigger.try_send(());
    }
}

impl Control {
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
            .filter(|s| s.spec.expiration_time.0.min(self.latest(s)) <= now)
            .map(|s| (s.name_any(), s.uid()))
            .collect();
        let ended = [ended, self.unheld().await].concat();
        for (name, uid) in ended {
            if !self.live() {
                return;
            }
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

    /// The sessions issued to warm sandbox pods whose pod or claim no longer holds them as it did,
    /// by name and UID; one the API server doesn't answer for stays until a sweep it does.
    async fn unheld(&self) -> Vec<(String, Option<String>)> {
        let sessions: Vec<Session> = self
            .inner
            .stores
            .sessions
            .state()
            .into_iter()
            .filter(|s| s.meta().deletion_timestamp.is_none() && s.annotations().contains_key(sandbox::POD_UID))
            .map(|s| (*s).clone())
            .collect();
        if sessions.is_empty() {
            return Vec::new();
        }
        let client = self.inner.sessions.clone().into_client();
        let pods: Api<Pod> = Api::namespaced(client.clone(), &self.inner.namespace);
        let resource = ApiResource::from_gvk(&GroupVersionKind::gvk(
            "extensions.agents.x-k8s.io",
            "v1beta1",
            "SandboxClaim",
        ));
        let claims: Api<DynamicObject> = Api::namespaced_with(client, &self.inner.namespace, &resource);
        let (pod_names, claim_names) = sandbox::named(&sessions);
        // Each pod and claim read once, all at once; one the API server doesn't answer for leaves its sessions be.
        let read_pods = future::join_all(pod_names.iter().map(|name| pods.get_opt(name))).await;
        let read_claims = future::join_all(claim_names.iter().map(|name| claims.get_opt(name))).await;
        let found_pods: BTreeMap<&String, Option<Pod>> = pod_names
            .iter()
            .zip(read_pods)
            .filter_map(|(n, r)| r.ok().map(|p| (n, p)))
            .collect();
        let found_claims: BTreeMap<&String, Option<DynamicObject>> = claim_names
            .iter()
            .zip(read_claims)
            .filter_map(|(n, r)| r.ok().map(|c| (n, c)))
            .collect();
        let mut unheld = Vec::new();
        for session in &sessions {
            let kept = session.annotations();
            let (Some(pod), Some(claim)) = (
                kept.get(sandbox::POD).and_then(|n| found_pods.get(n)),
                kept.get(sandbox::CLAIM).and_then(|n| found_claims.get(n)),
            ) else {
                continue;
            };
            if !sandbox::still_held(session, pod.as_ref(), claim.as_ref()) {
                unheld.push((session.name_any(), session.uid()));
            }
        }
        unheld
    }

    /// Watches `namespace`, and the cluster's Nodes, through a client made from `config` with
    /// its read timeout set; keeps each `ModelDeployment`'s and `Tool`'s status current, and with
    /// `tools_config`, agentgateway's configuration in that `ConfigMap`; and deletes sessions as
    /// they end, none living past `max_session_lifetime`. Run one per namespace, since each
    /// writes the statuses. Run in `pod`, the gateway's own, those writes wait until no older
    /// gateway pod of its release may still make them, as in a rollout, which starts the new pod
    /// before the old one stops. Until `stop_writing`, no task
    /// in the returned set ends: if one does, by panicking, exit so that the process restarts,
    /// since a stopped watch would leave changes in Kubernetes, deleted users among them,
    /// unapplied.
    #[expect(clippy::too_many_lines, reason = "one task a watch or writer")]
    pub fn start(
        mut config: Config,
        namespace: &str,
        max_session_lifetime: Duration,
        tools_config: Option<Agentgateway>,
        pod: Option<String>,
    ) -> Result<(Self, JoinSet<()>), kube::Error> {
        config.read_timeout = Some(READ_TIMEOUT);
        config.reset_reader_on_write = true;
        let client = Client::try_from(config)?;
        let (users, users_writer) = reflector::store();
        let (sessions, sessions_writer) = reflector::store();
        let (models, models_writer) = reflector::store();
        let (deployments, deployments_writer) = reflector::store();
        let (nodes, nodes_writer) = reflector::store();
        let (endpoint_slices, endpoint_slices_writer) = reflector::store();
        let (tools, tools_writer) = reflector::store();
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
            Api::namespaced(client.clone(), namespace),
            namespace,
            max_session_lifetime,
        );
        let all = || watcher::Config::default().timeout(WATCH_TIMEOUT_SECS);
        let deployments = Api::<ModelDeployment>::namespaced(client.clone(), namespace);
        let tools = Api::<Tool>::namespaced(client.clone(), namespace);
        // A deployment's status follows its Model, its Node, and its engine's EndpointSlices; a
        // tool's, its server's EndpointSlices; agentgateway's configuration, the Tools.
        let (deployments_trigger, deployments_triggered) = mpsc::channel(1);
        let (tools_trigger, tools_triggered) = mpsc::channel(1);
        let (config_trigger, config_triggered) = mpsc::channel(1);
        let mut tasks = JoinSet::new();
        if let Some(own) = pod.clone() {
            control.inner.writes.send_replace(Writes::Held);
            let (store, writer) = reflector::store();
            let changes = watcher(
                Api::namespaced(client.clone(), namespace),
                watcher::Config::default().labels(GATEWAYS),
            )
            .default_backoff()
            .reflect(writer);
            tasks.spawn(while_older(changes, store, own, control.clone()));
        }
        tasks.spawn(mirror(
            Api::<User>::namespaced(client.clone(), namespace),
            all(),
            users_writer,
            control.clone(),
            Vec::new(),
        ));
        tasks.spawn(mirror(
            Api::<Session>::namespaced(client.clone(), namespace),
            all(),
            sessions_writer,
            control.clone(),
            Vec::new(),
        ));
        tasks.spawn(mirror(
            Api::<Model>::namespaced(client.clone(), namespace),
            all(),
            models_writer,
            control.clone(),
            vec![deployments_trigger.clone()],
        ));
        tasks.spawn(mirror(
            Api::<Node>::all(client.clone()),
            all(),
            nodes_writer,
            control.clone(),
            vec![deployments_trigger.clone()],
        ));
        // And what it read of the Lemonade pods.
        tasks.spawn(lemonades_read(control.clone(), deployments_trigger.clone()));
        tasks.spawn(lemonades::tend(client.clone(), control.clone()));
        tasks.spawn(mirror(
            Api::<EndpointSlice>::namespaced(client.clone(), namespace),
            all().labels(SERVICE_SLICES),
            endpoint_slices_writer,
            control.clone(),
            vec![deployments_trigger, tools_trigger],
        ));
        tasks.spawn(mirror(
            deployments.clone(),
            all(),
            deployments_writer,
            control.clone(),
            Vec::new(),
        ));
        tasks.spawn(mirror(
            tools.clone(),
            all(),
            tools_writer,
            control.clone(),
            vec![config_trigger],
        ));
        tasks.spawn(sweeps(control.clone()));
        tasks.spawn(judge(deployments, control.clone(), deployments_triggered, pod.clone()));
        tasks.spawn(judge(tools, control.clone(), tools_triggered, pod));
        if let Some(agentgateway) = tools_config {
            tasks.spawn(configure_tools(
                Api::namespaced(client, namespace),
                agentgateway,
                control.clone(),
                config_triggered,
            ));
        }
        Ok((control, tasks))
    }
}

/// A kind whose status control writes: its conditions of `CONDITION_TYPES`.
trait Judged:
    Resource<DynamicType = ()>
    + HasStatus<Status = ResourceStatus>
    + Clone
    + DeserializeOwned
    + Debug
    + Send
    + Sync
    + 'static
{
    fn conditions(&self, control: &Control) -> Vec<(&'static str, bool, &'static str, String)>;
}

impl Judged for ModelDeployment {
    fn conditions(&self, control: &Control) -> Vec<(&'static str, bool, &'static str, String)> {
        control.conditions(self).into()
    }
}

impl Judged for Tool {
    fn conditions(&self, control: &Control) -> Vec<(&'static str, bool, &'static str, String)> {
        vec![control.tool_conditions(self)]
    }
}

/// Keeps every `K`'s status current, once control's caches have synced and its writers run, and
/// again for all of them on each `triggered`, until they stop; reports its Events as from `pod`.
async fn judge<K: Judged>(api: Api<K>, control: Control, triggered: mpsc::Receiver<()>, pod: Option<String>) {
    let kind = K::kind(&()).to_string();
    let reporter = Reporter {
        controller: FIELD_MANAGER.to_owned(),
        instance: pod,
    };
    let context = Arc::new(Context {
        control,
        api: api.clone(),
        recorder: Recorder::new(api.clone().into_client(), reporter),
    });
    // Until every cache has listed, a deployment's Model or Node reads as missing.
    context.control.synced().await;
    if !context.control.writing().await {
        return;
    }
    // Its own watch and cache: reconcile reads only its copy of the object and control's caches
    // of the rest, so the two caches never need to agree.
    Controller::new(api, watcher::Config::default().timeout(WATCH_TIMEOUT_SECS))
        .reconcile_all_on(triggered)
        .graceful_shutdown_on(context.control.until_stopped())
        .run(reconcile, error_policy, context)
        .for_each(|result| {
            match result {
                Err(controller::Error::QueueError(error)) => tracing::event!(
                    tracing::Level::WARN,
                    { l8s.kind = kind, error.r#type = watch_failure(&error) },
                    "a watch failed"
                ),
                Err(controller::Error::RunnerError(error)) => tracing::event!(
                    tracing::Level::WARN,
                    { l8s.kind = kind, error.r#type = %error },
                    "writing statuses stopped"
                ),
                // A deleted object, and a failed write, which `error_policy` logs.
                _ => {}
            }
            future::ready(())
        })
        .await;
}

struct Context<K: Judged> {
    control: Control,
    api: Api<K>,
    recorder: Recorder,
}

/// Writes the object's conditions with a server-side apply, unless they
/// already say exactly that, so writing a status doesn't wake the watch into another write.
/// Other writers' conditions are left alone. A condition written with a reason of `NEEDS_ACTION`
/// it didn't have is also published as a Warning Event.
async fn reconcile<K: Judged>(object: Arc<K>, context: Arc<Context<K>>) -> Result<Action, kube::Error> {
    if !context.control.live() {
        return Ok(Action::requeue(RETRY));
    }
    let held: Vec<&Condition> = object
        .status()
        .iter()
        .flat_map(|s| &s.conditions)
        .filter(|c| CONDITION_TYPES.contains(&c.type_.as_str()))
        .collect();
    let conditions: Vec<Condition> = object
        .conditions(&context.control)
        .into_iter()
        .map(|(kind, status, reason, message)| {
            let status = if status { "True" } else { "False" }.to_owned();
            let previous = held.iter().find(|c| c.type_ == kind);
            Condition {
                last_transition_time: previous
                    .filter(|c| c.status == status)
                    .map_or_else(|| Time(Timestamp::now()), |c| c.last_transition_time.clone()),
                message,
                observed_generation: object.meta().generation,
                reason: reason.to_owned(),
                status,
                type_: kind.to_owned(),
            }
        })
        .collect();
    if conditions.len() != held.len() || !conditions.iter().all(|c| held.contains(&c)) {
        let patch = json!({
            "apiVersion": K::api_version(&()),
            "kind": K::kind(&()),
            "status": {"conditions": conditions},
        });
        context
            .api
            .patch_status(
                &object.name_any(),
                &PatchParams::apply(FIELD_MANAGER).force(),
                &Patch::Apply(patch),
            )
            .await?;
        // A shutdown lets this write finish, but nothing after it start.
        if !context.control.live() {
            return Ok(Action::await_change());
        }
        let entered = conditions.iter().filter(|c| {
            NEEDS_ACTION.contains(&c.reason.as_str())
                && !held.iter().any(|h| h.type_ == c.type_ && h.reason == c.reason)
        });
        for condition in entered {
            let mut note = condition.message.clone();
            // The API server takes an Event's note up to 1 kB.
            note.truncate(note.floor_char_boundary(1024));
            let event = Event {
                type_: EventType::Warning,
                reason: condition.reason.clone(),
                note: Some(note),
                action: "Judge".to_owned(),
                secondary: None,
            };
            let published = context.recorder.publish(&event, &object.object_ref(&())).await;
            if let Err(error) = published {
                tracing::event!(
                    tracing::Level::WARN,
                    { l8s.kind = %K::kind(&()), error.r#type = api_failure(&error), l8s.object.uid = object.uid() },
                    "publishing an Event failed"
                );
            }
        }
    }
    Ok(Action::await_change())
}

#[expect(clippy::needless_pass_by_value, reason = "the signature kube's Controller calls")]
fn error_policy<K: Judged>(object: Arc<K>, error: &kube::Error, _: Arc<Context<K>>) -> Action {
    tracing::event!(
        tracing::Level::WARN,
        { l8s.kind = %K::kind(&()), error.r#type = api_failure(error), l8s.object.uid = object.uid() },
        "writing a status failed"
    );
    Action::requeue(RETRY)
}

/// Where control writes agentgateway's configuration, and what its tools' Services are named under.
#[derive(Debug, Clone)]
pub struct Agentgateway {
    /// The `ConfigMap` that holds it, as `config.yaml`.
    pub config_map: String,
    /// The cluster's DNS domain, such as `cluster.local`.
    pub cluster_domain: String,
}

/// Keeps agentgateway's configuration, `config.yaml` in its `ConfigMap`, equal to `tools_config`,
/// once control's caches have synced and its writers run, until they stop: applied at each change
/// to the Tools and every `RETRY`, so an edit or a deletion of it lasts at most that long. The
/// chart makes the `ConfigMap`; control owns its data.
async fn configure_tools(
    api: Api<ConfigMap>,
    agentgateway: Agentgateway,
    control: Control,
    mut triggered: mpsc::Receiver<()>,
) {
    let Agentgateway {
        config_map: name,
        cluster_domain,
    } = agentgateway;
    control.synced().await;
    if !control.writing().await {
        return;
    }
    let mut stopped = pin!(control.until_stopped());
    loop {
        let patch = json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "data": {"config.yaml": control.tools_config(&cluster_domain).to_string()},
        });
        // An apply of what the ConfigMap already holds writes nothing.
        if control.live()
            && let Err(error) = api
                .patch(&name, &PatchParams::apply(FIELD_MANAGER).force(), &Patch::Apply(patch))
                .await
        {
            tracing::event!(
                tracing::Level::WARN,
                { error.r#type = api_failure(&error) },
                "writing agentgateway's configuration failed"
            );
        }
        tokio::select! {
            biased;
            () = &mut stopped => return,
            next = triggered.next() => if next.is_none() { return },
            () = tokio::time::sleep(RETRY) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use k8s_openapi::api::core::v1::{Node, Pod};
    use k8s_openapi::api::discovery::v1::EndpointSlice;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
    use k8s_openapi::jiff::{SignedDuration, Timestamp};
    use kube::core::Status;
    use kube::runtime::reflector::{self, store::Writer};
    use kube::runtime::{WatchStreamExt, watcher};
    use kube::{Api, Client, Config};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::time::Instant;

    use futures::channel::mpsc;

    use super::{
        Agentgateway, Context, READ_TIMEOUT, Recorder, configure_tools, error_policy, older, reconcile, sweeps,
    };
    use crate::crd::{Model, ModelDeployment, Session, SessionSpec, Tool, User};
    use crate::facts::{
        Control, PROBE_INTERVAL, PROBE_TIMEOUT, STALE_AFTER, Stores, Writes, api_failure, mirror, probe, watch_failure,
    };

    /// Control deleting sessions through `client`, with every kind but `EndpointSlice` listed.
    fn control_through(client: Client) -> (Control, Writer<Session>) {
        let (sessions, mut writer) = reflector::store();
        writer.apply_watcher_event(&watcher::Event::InitDone);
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
        control.observe::<User>(&Ok(watcher::Event::InitDone));
        control.observe::<Session>(&Ok(watcher::Event::InitDone));
        control.observe::<Model>(&Ok(watcher::Event::InitDone));
        control.observe::<ModelDeployment>(&Ok(watcher::Event::InitDone));
        control.observe::<Node>(&Ok(watcher::Event::InitDone));
        control.observe::<Tool>(&Ok(watcher::Event::InitDone));
        (control, writer)
    }

    /// An API server that counts each connection, then holds it open without answering, or,
    /// unless `hold`, drops it at once. Returns its URL and the count.
    async fn api_server(hold: bool) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let accepted = Arc::new(AtomicUsize::new(0));
        tokio::spawn({
            let accepted = accepted.clone();
            async move {
                let mut unanswered = Vec::new();
                loop {
                    let connection = listener.accept().await.unwrap();
                    accepted.fetch_add(1, Ordering::SeqCst);
                    if hold {
                        unanswered.push(connection);
                    }
                }
            }
        });
        (url, accepted)
    }

    /// A session that expired a minute ago, and is being deleted if `deleting`.
    fn expired(name: &str, deleting: bool) -> watcher::Event<Session> {
        watcher::Event::Apply(Session {
            metadata: ObjectMeta {
                name: Some(name.to_owned()),
                namespace: Some("lemonade".to_owned()),
                uid: Some(format!("uid-{name}")),
                creation_timestamp: Some(Time(Timestamp::now())),
                deletion_timestamp: deleting.then(|| Time(Timestamp::now())),
                ..ObjectMeta::default()
            },
            spec: SessionSpec {
                label: Vec::new(),
                expiration_time: Time(Timestamp::now() - SignedDuration::from_mins(1)),
                class: crate::crd::Class::default(),
            },
        })
    }

    /// Lets the timer run through `count` sweep ticks.
    async fn sweep_ticks(count: usize) {
        for _ in 0..count {
            tokio::time::advance(super::SWEEP_INTERVAL).await;
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_sweep_runs_at_a_time() {
        let (url, accepted) = api_server(true).await;
        let (control, mut sessions) = control_through(Client::try_from(Config::new(url.parse().unwrap())).unwrap());
        sessions.apply_watcher_event(&expired("key", false));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        tokio::spawn(sweeps(control));

        sweep_ticks(6).await;
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_sweep_skips_sessions_being_deleted_and_stops_at_its_first_failure() {
        let (url, accepted) = api_server(false).await;
        let (control, mut sessions) = control_through(Client::try_from(Config::new(url.parse().unwrap())).unwrap());
        sessions.apply_watcher_event(&expired("held-by-a-finalizer", true));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        tokio::spawn(sweeps(control));
        sweep_ticks(1).await;
        assert_eq!(accepted.load(Ordering::SeqCst), 0);

        sessions.apply_watcher_event(&expired("key-1", false));
        sessions.apply_watcher_event(&expired("key-2", false));
        sweep_ticks(1).await;
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn sweeps_end_once_control_stops_writing() {
        let (url, accepted) = api_server(false).await;
        let (control, mut sessions) = control_through(Client::try_from(Config::new(url.parse().unwrap())).unwrap());
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        let sweeping = tokio::spawn(sweeps(control.clone()));
        control.stop_writing();
        sessions.apply_watcher_event(&expired("key", false));
        sweep_ticks(2).await;
        assert_eq!(accepted.load(Ordering::SeqCst), 0);
        assert!(sweeping.is_finished());
    }

    /// Control through an API server that, at each request, stops control's writers, then
    /// answers `status` with `body`; with the server's client and its count of requests.
    async fn stopping_api_server(
        status: &'static str,
        body: &'static str,
    ) -> (Control, Writer<Session>, Client, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let client = Client::try_from(Config::new(url.parse().unwrap())).unwrap();
        let (control, sessions) = control_through(client.clone());
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        let requests = Arc::new(AtomicUsize::new(0));
        tokio::spawn({
            let (control, requests) = (control.clone(), requests.clone());
            async move {
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    requests.fetch_add(1, Ordering::SeqCst);
                    control.stop_writing();
                    let mut read = Vec::new();
                    while !read.ends_with(b"\r\n\r\n") {
                        let mut byte = [0u8; 1];
                        if socket.read(&mut byte).await.unwrap() == 0 {
                            break;
                        }
                        read.push(byte[0]);
                    }
                    let headers = String::from_utf8_lossy(&read).to_ascii_lowercase();
                    let length = headers
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length: "))
                        .map_or(0, |n| n.trim().parse().unwrap());
                    socket.read_exact(&mut vec![0; length]).await.unwrap();
                    let answer = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(answer.as_bytes()).await.unwrap();
                }
            }
        });
        (control, sessions, client, requests)
    }

    #[tokio::test]
    async fn a_sweep_already_running_deletes_nothing_once_control_stops_writing() {
        let gone = r#"{"kind":"Status","apiVersion":"v1","status":"Failure","reason":"NotFound","code":404}"#;
        let (control, mut sessions, _, deletes) = stopping_api_server("404 Not Found", gone).await;
        sessions.apply_watcher_event(&expired("key-1", false));
        sessions.apply_watcher_event(&expired("key-2", false));
        control.sweep().await;
        assert_eq!(deletes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_status_write_under_way_when_control_stops_writing_publishes_no_event() {
        let deployment = r#"{"apiVersion":"l8s.lemonade-server.ai/v1alpha1","kind":"ModelDeployment","metadata":{"name":"engine","namespace":"lemonade","uid":"uid-engine"},"spec":{"nodeName":"node-a","modelName":"qwen3","trustedFor":[],"engineServiceName":"engine"}}"#;
        let (control, _, client, requests) = stopping_api_server("200 OK", deployment).await;
        let context = Arc::new(Context {
            control,
            api: Api::namespaced(client.clone(), "lemonade"),
            recorder: Recorder::new(client, "l8s-control".into()),
        });
        let deployment: ModelDeployment = serde_json::from_str(deployment).unwrap();
        reconcile(Arc::new(deployment), context).await.unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_queued_tools_change_writes_no_configuration_once_control_stops_writing() {
        // Without an order between them, each round's two ready branches are picked about half
        // the time each.
        for _ in 0..16 {
            let (control, _, client, requests) =
                stopping_api_server("200 OK", r#"{"apiVersion":"v1","kind":"ConfigMap"}"#).await;
            let (mut trigger, triggered) = mpsc::channel(1);
            trigger.try_send(()).unwrap();
            let agentgateway = Agentgateway {
                config_map: "agentgateway".to_owned(),
                cluster_domain: "cluster.local".to_owned(),
            };
            let api = Api::namespaced(client, "lemonade");
            tokio::time::timeout(
                Duration::from_secs(10),
                configure_tools(api, agentgateway, control, triggered),
            )
            .await
            .unwrap();
            assert_eq!(requests.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_tool_of_an_older_shape_is_logged_by_uid_with_the_fix() {
        let list = r#"{"apiVersion":"l8s.lemonade-server.ai/v1alpha1","kind":"ToolList","metadata":{},"items":[{"metadata":{"name":"docs","namespace":"lemonade","uid":"uid-docs"},"spec":{"server":{"serviceName": "docs","port":8080},"capabilities":{"internet":true},"approvedFor":[],"isolation":"PerCall","tools":["fetch"]}}]}"#;
        let (control, _, client, _) = stopping_api_server("200 OK", list).await;
        let written = Written::default();
        let writer = written.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_writer(move || writer.clone())
            .finish();
        let _logging = tracing::subscriber::set_default(subscriber);
        let mirroring = tokio::spawn(mirror(
            Api::<Tool>::namespaced(client, "lemonade"),
            watcher::Config::default(),
            reflector::store().1,
            control,
            Vec::new(),
        ));
        let logged = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let lines = String::from_utf8(written.0.lock().unwrap().clone()).unwrap();
                if let Some(line) = lines.lines().find(|l| l.contains(r#""level":"ERROR""#)) {
                    break serde_json::from_str::<serde_json::Value>(line).unwrap();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        mirroring.abort();
        assert_eq!(logged["l8s.object.uid"], "uid-docs", "{logged}");
        assert_eq!(logged["l8s.kind"], "Tool", "{logged}");
        let message = logged["message"].as_str().unwrap();
        assert!(
            message.ends_with("apply it again in this version's shape, or delete it"),
            "{logged}"
        );
    }

    /// An API server that answers each list after `delay`, with no items, or never if `None`.
    async fn slow_api_server(delay: Option<Duration>) -> Client {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    loop {
                        let mut chunk = [0u8; 1024];
                        let Ok(n) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        request.extend_from_slice(&chunk[..n]);
                        if !request.ends_with(b"\r\n\r\n") {
                            continue;
                        }
                        request.clear();
                        let Some(delay) = delay else {
                            std::future::pending::<()>().await;
                            return;
                        };
                        tokio::time::sleep(delay).await;
                        let list = r#"{"apiVersion":"meta.k8s.io/v1","kind":"PartialObjectMetadataList","metadata":{},"items":[]}"#;
                        let answer = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{list}",
                            list.len()
                        );
                        if socket.write_all(answer.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let mut config = Config::new(url.parse().unwrap());
        config.read_timeout = Some(READ_TIMEOUT);
        Client::try_from(config).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_api_server_fails_its_round_trips_only_until_they_are_answered() {
        let late = PROBE_TIMEOUT + Duration::from_secs(2);
        let client = slow_api_server(Some(late)).await;
        let (control, _sessions) = control_through(client.clone());
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        tokio::spawn(probe(Api::<User>::namespaced(client, "lemonade"), control.clone()));
        let mut failing = 0;
        let started = Instant::now();
        while started.elapsed() < PROBE_INTERVAL * 20 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert!(control.current().is_ok(), "ready after {:?}", started.elapsed());
            failing += usize::from(control.failing());
        }
        // Failing for the 2 s of each 10 between its probe's timeout and its answer.
        assert!((70..=90).contains(&failing), "{failing}");
    }

    #[tokio::test(start_paused = true)]
    async fn an_api_server_that_never_answers_makes_control_refuse_within_75_s() {
        let client = slow_api_server(None).await;
        let (control, _sessions) = control_through(client.clone());
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        tokio::spawn(probe(Api::<User>::namespaced(client, "lemonade"), control.clone()));
        let started = Instant::now();
        while control.current().is_ok() {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let refused = started.elapsed();
        assert!(
            refused >= PROBE_TIMEOUT + STALE_AFTER
                && refused <= PROBE_INTERVAL + PROBE_TIMEOUT + STALE_AFTER + Duration::from_secs(1),
            "{refused:?}"
        );
    }

    #[tokio::test]
    async fn a_writing_pod_holds_again_once_a_pod_of_its_second_sorts_older() {
        let client = Client::try_from(Config::new("http://127.0.0.1:1".parse().unwrap())).unwrap();
        let (control, _) = control_through(client);
        control.inner.writes.send_replace(Writes::Held);
        let pod = |name: &str| {
            serde_json::from_value::<Pod>(json!({
                "metadata": {
                    "name": name,
                    "creationTimestamp": "2026-12-28T11:00:00Z",
                    "labels": {"app.kubernetes.io/instance": "l8s"},
                },
                "status": {"phase": "Running"},
            }))
            .unwrap()
        };
        let (store, writer) = reflector::store();
        let (events, received) = futures::channel::mpsc::unbounded();
        let changes = received.reflect(writer);
        tokio::spawn(super::while_older(changes, store, "gw-z".to_owned(), control.clone()));
        for event in [
            watcher::Event::Init,
            watcher::Event::InitApply(pod("gw-z")),
            watcher::Event::InitDone,
        ] {
            events.unbounded_send(Ok(event)).unwrap();
        }
        let wait = |want: Writes| {
            let mut state = control.inner.writes.subscribe();
            async move {
                tokio::time::timeout(Duration::from_secs(5), state.wait_for(|w| *w == want))
                    .await
                    .is_ok()
            }
        };
        assert!(wait(Writes::Live).await, "alone, it writes");
        // Created in the same second, gw-a sorts first by name, and writes once it starts.
        events.unbounded_send(Ok(watcher::Event::Apply(pod("gw-a")))).unwrap();
        assert!(wait(Writes::Held).await, "both would write");
    }

    #[test]
    fn a_gateway_pod_waits_for_each_older_one_of_its_release_that_may_still_write() {
        let now: Timestamp = "2026-12-28T12:00:00Z".parse().unwrap();
        let pod = |name: &str, created: &str, release: &str, phase: &str, deleting: Option<&str>| {
            Arc::new(
                serde_json::from_value::<Pod>(json!({
                    "metadata": {
                        "name": name,
                        "creationTimestamp": created,
                        "deletionTimestamp": deleting,
                        "labels": {"app.kubernetes.io/instance": release},
                    },
                    "status": {"phase": phase},
                }))
                .unwrap(),
            )
        };
        let own = pod("gw-b", "2026-12-28T11:00:00Z", "l8s", "Running", None);
        let cases = [
            (pod("gw-z", "2026-12-28T10:00:00Z", "l8s", "Running", None), vec![None]),
            (pod("gw-a", "2026-12-28T11:00:00Z", "l8s", "Pending", None), vec![None]),
            (pod("gw-c", "2026-12-28T11:00:00Z", "l8s", "Running", None), vec![]),
            (pod("gw-y", "2026-12-28T11:30:00Z", "l8s", "Running", None), vec![]),
            (pod("gw-z", "2026-12-28T10:00:00Z", "other", "Running", None), vec![]),
            (pod("gw-z", "2026-12-28T10:00:00Z", "l8s", "Failed", None), vec![]),
            (pod("gw-z", "2026-12-28T10:00:00Z", "l8s", "Succeeded", None), vec![]),
            (
                pod(
                    "gw-z",
                    "2026-12-28T10:00:00Z",
                    "l8s",
                    "Running",
                    Some("2026-12-28T12:05:00Z"),
                ),
                vec![Some("2026-12-28T12:05:00Z".parse().unwrap())],
            ),
            (
                pod(
                    "gw-z",
                    "2026-12-28T10:00:00Z",
                    "l8s",
                    "Running",
                    Some("2026-12-28T12:00:00Z"),
                ),
                vec![],
            ),
        ];
        for (other, waits) in cases {
            assert_eq!(
                older(&[own.clone(), other.clone()], "gw-b", now),
                waits,
                "{:?}",
                other.metadata
            );
        }
        let lone = pod("gw-z", "2026-12-28T10:00:00Z", "l8s", "Running", None);
        assert_eq!(older(&[lone], "gw-b", now), vec![], "without its own pod");
    }

    /// What a log writer has written.
    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Written {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_failed_status_write_names_its_object_by_uid_in_l8s_s_namespace() {
        let client = Client::try_from(Config::new("http://127.0.0.1:1".parse().unwrap())).unwrap();
        let (control, _) = control_through(client.clone());
        let deployment: ModelDeployment = serde_json::from_value(json!({
            "metadata": {"name": "engine", "namespace": "lemonade", "uid": "uid-engine"},
            "spec": {"nodeName": "node-a", "modelName": "qwen3", "trustedFor": [], "engineServiceName": "engine"},
        }))
        .unwrap();
        let context = Arc::new(Context {
            control,
            api: Api::namespaced(client.clone(), "lemonade"),
            recorder: Recorder::new(client, "l8s-control".into()),
        });
        let written = Written::default();
        let writer = written.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            error_policy(
                Arc::new(deployment),
                &kube::Error::Api(Box::new(Status {
                    code: 409,
                    reason: "Conflict".to_owned(),
                    ..Status::default()
                })),
                context,
            );
        });
        let line: serde_json::Value = serde_json::from_slice(&written.0.lock().unwrap()).unwrap();
        assert_eq!(line["l8s.object.uid"], "uid-engine", "{line}");
    }

    #[test]
    fn a_failed_call_is_told_without_its_message() {
        let forbidden = || {
            kube::Error::Api(Box::new(Status {
                code: 403,
                reason: "Forbidden".to_owned(),
                message: r#"users.l8s.lemonade-server.ai "alice" is forbidden: User "system:serviceaccount:lemonade:l8s-control" cannot list resource"#.to_owned(),
                ..Status::default()
            }))
        };

        assert_eq!(api_failure(&forbidden()), "403 Forbidden");
        assert_eq!(
            watch_failure(&watcher::Error::WatchFailed(forbidden())),
            "403 Forbidden"
        );
    }
}
