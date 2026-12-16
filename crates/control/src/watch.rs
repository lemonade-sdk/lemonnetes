//! Control's watches: one kube reflector per kind, which `Control` decides from; kube
//! `Controller`s that write each `ModelDeployment`'s and `Tool`'s verdict into its status; a
//! writer of agentgateway's configuration; and a timer for what no watch reports, sessions
//! expiring and watches failing too long.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::hash::{BuildHasher, RandomState};
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc;
use futures::{StreamExt, future};
use k8s_openapi::api::core::v1::{ConfigMap, Node};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use k8s_openapi::jiff::Timestamp;
use kube::api::{ListParams, Patch, PatchParams};
use kube::runtime::controller::{self, Action, Controller};
use kube::runtime::reflector::{self, store::Writer};
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Client, Config, Resource, ResourceExt};
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior};

use crate::control::{CONDITION_TYPES, Control, Shown, Stores};
use crate::crd::{Model, ModelDeployment, ResourceStatus, Session, Tool, User};
use crate::lemonades;
use crate::sync::Mutex;

const FIELD_MANAGER: &str = "l8s-control";
/// Every Service's `EndpointSlices`, whoever keeps them: kube-proxy routes over all of them.
const SERVICE_SLICES: &str = "kubernetes.io/service-name";
/// The first retry of a failed status write; each further failure doubles it, up to `MAX_RETRY`.
const FIRST_RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(300);
/// The server-side timeout of each watch call: kube's watcher takes a connection that stays
/// silent 5 s past it for dead.
const WATCH_TIMEOUT_SECS: u32 = 20;
/// How long any call waits for the API server to answer: past a healthy watch's silences, so it
/// catches only a dead connection, such as one under a list.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// How often control sweeps ended sessions besides at each deadline.
const SWEEP_INTERVAL: Duration = Duration::from_secs(10);
/// How often control makes a round-trip for each kind it watches, and how long until an unanswered
/// one counts as failing: together, the 15 s within which an API server that stopped answering
/// counts as failing. An answer that comes later, within `READ_TIMEOUT`, clears it, so a slow API
/// server never reaches `STALE_AFTER`.
const PROBE_INTERVAL: Duration = Duration::from_secs(10);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// A failed call to the API server, without its message, which can name a person: the object
/// the call was about, or the user it ran as.
pub(crate) fn api_failure(error: &kube::Error) -> String {
    match error {
        kube::Error::Api(status) => format!("{} {}", status.code, status.reason),
        kube::Error::SerdeError(e) => format!("a response didn't parse ({:?})", e.classify()),
        other => other.to_string(),
    }
}

/// A failed watch, told as `api_failure` tells a failed call.
fn watch_failure(error: &watcher::Error) -> String {
    match error {
        watcher::Error::InitialListFailed(e)
        | watcher::Error::WatchStartFailed(e)
        | watcher::Error::WatchFailed(e) => api_failure(e),
        watcher::Error::WatchError(e) => format!("{} {}", e.code, e.reason),
        other @ watcher::Error::NoResourceVersion => other.to_string(),
    }
}

/// Keeps `writer`'s cache equal to the API server's view of `api`, without managed fields, and
/// tells control of each event once it's in the cache. Each change sends on every one of
/// `triggers`. After a failure of the watch, which is logged, it backs off and starts a new watch,
/// which lists everything again: kube's watcher recovers from some failures without an event,
/// which would leave control unable to tell that its cache is current again. Its `probe` runs
/// beside it, and never restarts it.
async fn mirror<K>(
    api: Api<K>,
    config: watcher::Config,
    mut writer: Writer<K>,
    control: Control,
    mut triggers: Vec<mpsc::Sender<()>>,
) where
    K: Resource<DynamicType = ()> + Clone + DeserializeOwned + Debug + Send + Sync + 'static,
{
    let mut probing = JoinSet::new();
    probing.spawn(probe(api.clone(), control.clone()));
    let mut backoff = watcher::DefaultBackoff::default();
    loop {
        let events = watcher(api.clone(), config.clone())
            .modify(|object| object.managed_fields_mut().clear());
        let mut events = pin!(events);
        while let Some(event) = events.next().await {
            if let Ok(event) = &event {
                writer.apply_watcher_event(event);
            }
            control.observe(&event);
            match &event {
                Ok(_) => {
                    for trigger in &mut triggers {
                        // A full channel already holds a pending run of what it triggers.
                        let _ = trigger.try_send(());
                    }
                }
                Err(error) => {
                    tracing::event!(
                        tracing::Level::WARN,
                        { l8s.kind = %K::kind(&()), error.r#type = watch_failure(error) },
                        "a watch failed"
                    );
                    break;
                }
            }
        }
        if let Some(wait) = backoff.next() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// Lists one object of `api`'s kind every `PROBE_INTERVAL`, starting at a random point in the
/// first, so the kinds' round-trips don't arrive together. One not answered within `PROBE_TIMEOUT`
/// records `K` as failing until a round-trip is answered, the late one included. kube's watcher
/// retries a watch that stops answering without an error, so only a round-trip of control's own
/// shows a stalled API server, while a quiet watch that works passes it.
async fn probe<K>(api: Api<K>, control: Control)
where
    K: Resource<DynamicType = ()> + Clone + DeserializeOwned + Debug + Send + Sync + 'static,
{
    let kind = K::kind(&());
    let offset = RandomState::new().hash_one(kind.as_ref()) % (PROBE_INTERVAL.as_secs() * 1000);
    let mut every = tokio::time::interval_at(
        Instant::now() + Duration::from_millis(offset),
        PROBE_INTERVAL,
    );
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        let params = ListParams::default().limit(1);
        let mut listed = pin!(api.list_metadata(&params));
        let answered = if let Ok(answered) = tokio::time::timeout(PROBE_TIMEOUT, &mut listed).await
        {
            answered
        } else {
            tracing::event!(
                tracing::Level::WARN,
                { l8s.kind = %kind, error.r#type = format!("no answer within {} s", PROBE_TIMEOUT.as_secs()) },
                "the API server didn't answer"
            );
            control.failed(&kind, Shown::RoundTrip);
            listed.await
        };
        match answered {
            Ok(_) => control.answered(&kind),
            Err(error) => {
                tracing::event!(
                    tracing::Level::WARN,
                    { l8s.kind = %kind, error.r#type = api_failure(&error) },
                    "the API server didn't answer"
                );
                control.failed(&kind, Shown::RoundTrip);
            }
        }
    }
}

/// Sweeps at each deadline no watch reports, once control's caches have synced, and every
/// `SWEEP_INTERVAL`, which also catches a session that arrived already ended or a delete that
/// failed. One sweep runs at a time, in a task of its own.
async fn deadlines(control: Control) {
    let mut since = (Timestamp::now(), Instant::now());
    control.synced().await;
    let mut sweeps = JoinSet::new();
    let mut sweep_interval = tokio::time::interval(SWEEP_INTERVAL);
    sweep_interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut updates = control.updates();
    let mut sweep = false;
    loop {
        // One `now` for both what has passed and what's next, so no deadline falls between.
        let now = (Timestamp::now(), Instant::now());
        if control.passed(since, now) {
            sweep = true;
        }
        since = now;
        while sweeps.try_join_next().is_some() {}
        if sweep && sweeps.is_empty() {
            let swept = control.clone();
            sweeps.spawn(async move { swept.sweep().await });
        }
        sweep = false;
        let next = control.next_deadline(now);
        tokio::select! {
            () = async {
                match next {
                    Some(wait) => tokio::time::sleep(wait).await,
                    None => future::pending().await,
                }
            } => {}
            sent = updates.changed() => if sent.is_err() { return },
            _ = sweep_interval.tick() => sweep = true,
        }
    }
}

/// Sends on `trigger` each time the engines a Lemonade has registered change.
async fn registered(control: Control, mut trigger: mpsc::Sender<()>) {
    let mut changes = control.registrations_changed();
    while changes.changed().await.is_ok() {
        // A full channel already holds a pending run of what it triggers.
        let _ = trigger.try_send(());
    }
}

impl Control {
    /// Watches `namespace`, and the cluster's Nodes, through a client made from `config` with
    /// its read timeout set; keeps each `ModelDeployment`'s and `Tool`'s status current, and with
    /// `tools_config`, agentgateway's configuration in that `ConfigMap`; and deletes sessions as
    /// they expire, none living past `max_session_lifetime`. Run one per namespace, since each
    /// writes the statuses. No task in the returned set ends while it runs: if one does, by
    /// panicking, exit so that the process restarts, since a stopped watch would leave changes in
    /// Kubernetes, deleted users among them, unapplied.
    pub fn start(
        mut config: Config,
        namespace: &str,
        max_session_lifetime: Duration,
        tools_config: Option<Agentgateway>,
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
        // And the engines each Lemonade has registered, as the gateway reads them.
        tasks.spawn(registered(control.clone(), deployments_trigger.clone()));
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
        tasks.spawn(deadlines(control.clone()));
        tasks.spawn(judge(deployments, control.clone(), deployments_triggered));
        tasks.spawn(judge(tools, control.clone(), tools_triggered));
        match tools_config {
            Some(agentgateway) => {
                tasks.spawn(configure_tools(
                    Api::namespaced(client, namespace),
                    agentgateway,
                    control.clone(),
                    config_triggered,
                ));
            }
            None => drop(config_triggered),
        }
        Ok((control, tasks))
    }
}

/// A kind whose status control writes: its `Accepted` and `Ready` conditions.
trait Judged:
    Resource<DynamicType = ()> + Clone + DeserializeOwned + Debug + Send + Sync + 'static
{
    fn conditions(&self, control: &Control) -> [(&'static str, bool, &'static str, String); 2];
    fn held(&self) -> Option<&ResourceStatus>;
}

impl Judged for ModelDeployment {
    fn conditions(&self, control: &Control) -> [(&'static str, bool, &'static str, String); 2] {
        control.conditions(self)
    }

    fn held(&self) -> Option<&ResourceStatus> {
        self.status.as_ref()
    }
}

impl Judged for Tool {
    fn conditions(&self, control: &Control) -> [(&'static str, bool, &'static str, String); 2] {
        control.tool_conditions(self)
    }

    fn held(&self) -> Option<&ResourceStatus> {
        self.status.as_ref()
    }
}

/// Keeps every `K`'s status current, once control's caches have synced, and again for all of
/// them on each `triggered`.
async fn judge<K: Judged>(api: Api<K>, control: Control, triggered: mpsc::Receiver<()>) {
    let kind = K::kind(&()).to_string();
    let context = Arc::new(Context {
        control,
        api: api.clone(),
        failures: Mutex::default(),
    });
    // Until every cache has listed, a deployment's Model or Node reads as missing.
    context.control.synced().await;
    // Its own watch and cache: reconcile reads only its copy of the object and control's caches
    // of the rest, so the two caches never need to agree.
    Controller::new(api, watcher::Config::default().timeout(WATCH_TIMEOUT_SECS))
        .reconcile_all_on(triggered)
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
    /// Consecutive failed status writes, by object UID.
    failures: Mutex<BTreeMap<String, u32>>,
}

/// Writes the object's `Accepted` and `Ready` conditions with a server-side apply, unless they
/// already say exactly that, so writing a status doesn't wake the watch into another write.
/// Other writers' conditions are left alone.
async fn reconcile<K: Judged>(
    object: Arc<K>,
    context: Arc<Context<K>>,
) -> Result<Action, kube::Error> {
    let held: Vec<&Condition> = object
        .held()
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
                last_transition_time: previous.filter(|c| c.status == status).map_or_else(
                    || Time(Timestamp::now()),
                    |c| c.last_transition_time.clone(),
                ),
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
    }
    if let Some(uid) = object.uid() {
        context.failures.lock().remove(&uid);
    }
    Ok(Action::await_change())
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the signature kube's Controller calls"
)]
fn error_policy<K: Judged>(
    object: Arc<K>,
    error: &kube::Error,
    context: Arc<Context<K>>,
) -> Action {
    let uid = object.uid().unwrap_or_default();
    let failures = {
        let mut failures = context.failures.lock();
        let count = failures.entry(uid.clone()).or_default();
        *count = count.saturating_add(1);
        *count
    };
    tracing::event!(
        tracing::Level::WARN,
        { l8s.kind = %K::kind(&()), error.r#type = api_failure(error), k8s.object.uid = uid, l8s.failures = failures },
        "writing a status failed"
    );
    let retry = FIRST_RETRY.saturating_mul(1 << failures.saturating_sub(1).min(16));
    Action::requeue(retry.min(MAX_RETRY))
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
/// once control's caches have synced, and again after each change to the Tools. The chart makes
/// the `ConfigMap`; control owns its data, and writes only a change.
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
    let mut written = None;
    let mut failures = 0u32;
    loop {
        let wanted = control.tools_config(&cluster_domain).to_string();
        if written.as_ref() != Some(&wanted) {
            let patch = json!({
                "apiVersion": "v1",
                "kind": "ConfigMap",
                "data": {"config.yaml": wanted},
            });
            match api
                .patch(
                    &name,
                    &PatchParams::apply(FIELD_MANAGER).force(),
                    &Patch::Apply(patch),
                )
                .await
            {
                Ok(_) => {
                    written = Some(wanted);
                    failures = 0;
                }
                Err(error) => {
                    failures = failures.saturating_add(1);
                    tracing::event!(
                        tracing::Level::WARN,
                        { error.r#type = api_failure(&error), l8s.failures = failures },
                        "writing agentgateway's configuration failed"
                    );
                    let retry = FIRST_RETRY.saturating_mul(1 << failures.saturating_sub(1).min(16));
                    tokio::time::sleep(retry.min(MAX_RETRY)).await;
                    continue;
                }
            }
        }
        if triggered.next().await.is_none() {
            return;
        }
    }
}

#[cfg(all(test, not(feature = "shuttle")))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use k8s_openapi::api::core::v1::Node;
    use k8s_openapi::api::discovery::v1::EndpointSlice;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
    use k8s_openapi::jiff::{SignedDuration, Timestamp};
    use kube::core::Status;
    use kube::runtime::reflector::{self, store::Writer};
    use kube::runtime::watcher;
    use kube::{Api, Client, Config};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::time::Instant;

    use super::{
        PROBE_INTERVAL, PROBE_TIMEOUT, READ_TIMEOUT, api_failure, deadlines, probe, watch_failure,
    };
    use crate::control::{Control, STALE_AFTER, Stores};
    use crate::crd::{Model, ModelDeployment, Session, SessionSpec, Tool, User};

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
                expires_at: Time(Timestamp::now() - SignedDuration::from_mins(1)),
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
        let (control, mut sessions) =
            control_through(Client::try_from(Config::new(url.parse().unwrap())).unwrap());
        sessions.apply_watcher_event(&expired("key", false));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        tokio::spawn(deadlines(control));

        sweep_ticks(6).await;
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_sweep_skips_sessions_being_deleted_and_stops_at_its_first_failure() {
        let (url, accepted) = api_server(false).await;
        let (control, mut sessions) =
            control_through(Client::try_from(Config::new(url.parse().unwrap())).unwrap());
        sessions.apply_watcher_event(&expired("held-by-a-finalizer", true));
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        tokio::spawn(deadlines(control));
        sweep_ticks(1).await;
        assert_eq!(accepted.load(Ordering::SeqCst), 0);

        sessions.apply_watcher_event(&expired("key-1", false));
        sessions.apply_watcher_event(&expired("key-2", false));
        sweep_ticks(1).await;
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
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
        tokio::spawn(probe(
            Api::<User>::namespaced(client, "lemonade"),
            control.clone(),
        ));
        let mut failing = 0;
        let started = Instant::now();
        while started.elapsed() < PROBE_INTERVAL * 20 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert!(
                control.current().is_ok(),
                "ready after {:?}",
                started.elapsed()
            );
            failing += usize::from(
                control
                    .next_deadline((Timestamp::now(), Instant::now()))
                    .is_some(),
            );
        }
        // Failing for the 2 s of each 10 between its probe's timeout and its answer.
        assert!((70..=90).contains(&failing), "{failing}");
    }

    #[tokio::test(start_paused = true)]
    async fn an_api_server_that_never_answers_makes_control_refuse_within_75_s() {
        let client = slow_api_server(None).await;
        let (control, _sessions) = control_through(client.clone());
        control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
        tokio::spawn(probe(
            Api::<User>::namespaced(client, "lemonade"),
            control.clone(),
        ));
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
