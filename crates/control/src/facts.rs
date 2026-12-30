//! What control decides from: kube's reflector stores, kept current by one watch per kind and
//! checked by round-trips of control's own, and what it read of the Lemonade pods.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::hash::{BuildHasher, RandomState};
use std::net::SocketAddr;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc;
use k8s_openapi::api::core::v1::Node;
use k8s_openapi::api::discovery::v1::EndpointSlice;
use kube::api::{DynamicObject, ListParams, ObjectList};
use kube::runtime::reflector::{ObjectRef, Store, store::Writer};
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Resource, ResourceExt};
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior};

use crate::call::ErrorCode;
use crate::crd::{Model, ModelDeployment, Session, Tool, User};
use crate::decide::Requests;

/// How long a kind may fail before control stops deciding from its cache. An API server that
/// stops answering fails each kind's round-trip within 15 s, so while it doesn't answer, a
/// revocation takes effect within 80 s.
pub const STALE_AFTER: Duration = Duration::from_secs(60);

/// The longest a session lives unless the operator sets another maximum: 30 days.
pub const DEFAULT_MAX_SESSION_LIFETIME: Duration = Duration::from_hours(30 * 24);

/// The kinds `Control::start` watches, one per field of `Stores`.
const WATCHED: usize = 7;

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
    pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) namespace: String,
    pub(crate) max_session_lifetime: Duration,
    pub(crate) stores: Stores,
    pub(crate) sessions: Api<Session>,
    pub(crate) requests: Mutex<Requests>,
    /// Ticks on every change to the caches.
    pub(crate) updates: watch::Sender<u64>,
    /// The kinds whose watch has listed everything once.
    pub(crate) listed: watch::Sender<BTreeSet<String>>,
    /// Since when each kind has failed, by what showed it.
    pub(crate) failing: Mutex<BTreeMap<(String, Shown), Instant>>,
    /// A change updates the deployments' statuses.
    pub(crate) lemonades: watch::Sender<Lemonades>,
    pub(crate) writes: watch::Sender<Writes>,
}

/// Whether control's writers run: held while an older gateway pod may still write, and stopped
/// once the gateway is told to stop, for the next pod to take over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Writes {
    Held,
    Live,
    Stopped,
}

/// What control last read of the Lemonade pods, from the gateway and from `lemonades`.
#[derive(Default, Clone, PartialEq)]
pub(crate) struct Lemonades {
    /// By endpoint, the engines its Lemonade has registered.
    pub(crate) registered: BTreeMap<String, BTreeSet<String>>,
    /// By endpoint, the engines its Lemonade has loaded.
    pub(crate) loaded: BTreeMap<String, BTreeSet<String>>,
    /// By pod address: whether the kubelet hasn't yet given it the memory its engines need, and
    /// the engines its `ConfigMap` lists.
    pub(crate) memory: BTreeMap<String, (bool, BTreeSet<String>)>,
    /// By pod address, the API server's refusal of the resize of its memory request.
    pub(crate) refused: BTreeMap<String, String>,
    /// By pod address, the kubelet's deferral of the resize of its memory request, which control
    /// took back.
    pub(crate) deferred: BTreeMap<String, String>,
    /// The endpoint of every Lemonade pod, a stopping one's included.
    pub(crate) pods: BTreeSet<String>,
}

/// What showed a kind failing: its watch, or a round-trip of control's own, each cleared only by
/// its own success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Shown {
    Watch,
    RoundTrip,
}

/// Every Service's `EndpointSlices`, whoever keeps them: kube-proxy routes over all of them.
pub(crate) const SERVICE_SLICES: &str = "kubernetes.io/service-name";

/// How often control makes a round-trip for each kind it watches, and how long until an unanswered
/// one counts as failing: together, the 15 s within which an API server that stopped answering
/// counts as failing. An answer that comes later, within `READ_TIMEOUT`, clears it, so a slow API
/// server never reaches `STALE_AFTER`.
pub(crate) const PROBE_INTERVAL: Duration = Duration::from_secs(10);

pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// A failed call to the API server, without its message, which can name a person, the object
/// the call was about, or a program the code runner ran.
pub fn api_failure(error: &kube::Error) -> String {
    match error {
        kube::Error::Api(status) => format!("{} {}", status.code, status.reason),
        kube::Error::SerdeError(e) => format!("a response didn't parse ({:?})", e.classify()),
        other => other.to_string(),
    }
}

/// A failed watch, told as `api_failure` tells a failed call.
pub(crate) fn watch_failure(error: &watcher::Error) -> String {
    match error {
        watcher::Error::InitialListFailed(e) | watcher::Error::WatchStartFailed(e) | watcher::Error::WatchFailed(e) => {
            api_failure(e)
        }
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
pub(crate) async fn mirror<K>(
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
        let events = watcher(api.clone(), config.clone()).modify(|object| object.managed_fields_mut().clear());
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
                    if matches!(error, watcher::Error::InitialListFailed(kube::Error::SerdeError(_))) {
                        unreadable(&api).await;
                    }
                    break;
                }
            }
        }
        if let Some(wait) = backoff.next() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// Logs each object of `api` that doesn't read as this version defines its kind, which fails
/// every list of the kind: one made before an upgrade that changed the kind's shape.
async fn unreadable<K>(api: &Api<K>)
where
    K: Resource<DynamicType = ()> + Clone + DeserializeOwned + Debug + Send + Sync + 'static,
{
    let Ok(request) = kube::core::Request::new(api.resource_url()).list(&ListParams::default()) else {
        return;
    };
    let client = api.clone().into_client();
    let Ok(list) = client.request::<ObjectList<DynamicObject>>(request).await else {
        return;
    };
    for object in list.items {
        let uid = object.uid();
        // Not serde's message, which can quote the object's values.
        if let Err(error) = serde_json::to_value(object).and_then(serde_json::from_value::<K>) {
            tracing::event!(
                tracing::Level::ERROR,
                { l8s.kind = %K::kind(&()), l8s.object.uid = uid, error.r#type = ?error.classify() },
                "an object doesn't read as this version of l8s defines its kind, so control can't start: apply it again in this version's shape, or delete it"
            );
        }
    }
}

/// Lists one object of `api`'s kind every `PROBE_INTERVAL`, starting at a random point in the
/// first, so the kinds' round-trips don't arrive together. One not answered within `PROBE_TIMEOUT`
/// records `K` as failing until a round-trip is answered, the late one included. kube's watcher
/// retries a watch that stops answering without an error, so only a round-trip of control's own
/// shows a stalled API server, while a quiet watch that works passes it.
pub(crate) async fn probe<K>(api: Api<K>, control: Control)
where
    K: Resource<DynamicType = ()> + Clone + DeserializeOwned + Debug + Send + Sync + 'static,
{
    let kind = K::kind(&());
    let offset = RandomState::new().hash_one(kind.as_ref()) % (PROBE_INTERVAL.as_secs() * 1000);
    let mut every = tokio::time::interval_at(Instant::now() + Duration::from_millis(offset), PROBE_INTERVAL);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        let params = ListParams::default().limit(1);
        let mut listed = pin!(api.list_metadata(&params));
        let answered = if let Ok(answered) = tokio::time::timeout(PROBE_TIMEOUT, &mut listed).await {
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

impl Control {
    /// Control over `stores`, deleting expired sessions through `sessions`; no session lives past
    /// `max_session_lifetime` from its creation. A caller that fills `stores` itself passes each
    /// event to `observe`, as `start`'s watches do.
    pub fn new(stores: Stores, sessions: Api<Session>, namespace: &str, max_session_lifetime: Duration) -> Self {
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
                lemonades: watch::Sender::new(Lemonades::default()),
                writes: watch::Sender::new(Writes::Live),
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
        self.inner.failing.lock().remove(&(kind.to_string(), Shown::Watch));
        self.inner.updates.send_modify(|count| *count += 1);
    }

    /// Records that `kind`'s watch, or a round-trip for it, as `by` says, failed. The first
    /// failure's time stands until that same source shows it works again.
    pub(crate) fn failed(&self, kind: &str, by: Shown) {
        self.inner
            .failing
            .lock()
            .entry((kind.to_owned(), by))
            .or_insert_with(Instant::now);
    }

    /// Records that a round-trip for `kind` was answered, so the API server works for it again.
    pub(crate) fn answered(&self, kind: &str) {
        self.inner.failing.lock().remove(&(kind.to_owned(), Shown::RoundTrip));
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

    pub(crate) fn get<K>(&self, store: &Store<K>, name: &str) -> Option<Arc<K>>
    where
        K: Resource<DynamicType = ()> + Clone,
    {
        store.get(&ObjectRef::new(name).within(&self.inner.namespace))
    }

    /// Changes what control read of the Lemonade pods with `change`, and if that changed it, wakes
    /// requests waiting for an engine and updates the deployments' statuses.
    fn read_lemonades(&self, change: impl FnOnce(&mut Lemonades)) {
        let changed = self.inner.lemonades.send_if_modified(|lemonades| {
            let before = lemonades.clone();
            change(lemonades);
            *lemonades != before
        });
        if changed {
            self.inner.updates.send_modify(|count| *count += 1);
        }
    }

    /// Records the engines each endpoint's Lemonade has registered: `None` for one that didn't
    /// say, which keeps what it last said. Endpoints left out are forgotten.
    pub fn registrations(&self, answers: impl IntoIterator<Item = (String, Option<BTreeSet<String>>)>) {
        self.read_lemonades(|lemonades| {
            lemonades.registered = answers
                .into_iter()
                .filter_map(|(endpoint, names)| {
                    let names = names.or_else(|| lemonades.registered.get(&endpoint).cloned())?;
                    Some((endpoint, names))
                })
                .collect();
        });
    }

    /// Records the engines each endpoint's Lemonade has loaded, by name without Lemonade's
    /// `user.`, as the gateway reads them: `None` for one that didn't say, which keeps what it last
    /// said while its pod runs, so a stopping engine's answers still count. Endpoints left out are
    /// forgotten.
    pub fn loads(&self, answers: impl IntoIterator<Item = (String, Option<BTreeSet<String>>)>) {
        self.read_lemonades(|lemonades| {
            lemonades.loaded = answers
                .into_iter()
                .filter_map(|(endpoint, names)| {
                    let names = names.or_else(|| {
                        lemonades
                            .pods
                            .contains(&endpoint)
                            .then(|| lemonades.loaded.get(&endpoint).cloned())
                            .flatten()
                    })?;
                    Some((endpoint, names))
                })
                .collect();
        });
    }

    /// Records the endpoint, address and port, of every Lemonade pod, a stopping one's included.
    pub fn lemonade_pods(&self, endpoints: BTreeSet<String>) {
        let hosts: BTreeSet<String> = endpoints
            .iter()
            .filter_map(|endpoint| endpoint.parse::<SocketAddr>().ok())
            .map(|endpoint| endpoint.ip().to_string())
            .collect();
        self.read_lemonades(|lemonades| {
            lemonades.memory.retain(|address, _| hosts.contains(address));
            lemonades.refused.retain(|address, _| hosts.contains(address));
            lemonades.deferred.retain(|address, _| hosts.contains(address));
            lemonades.pods = endpoints;
        });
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
        endpoints.extend(self.inner.lemonades.borrow().pods.iter().cloned());
        Some(endpoints)
    }

    /// Records whether the Lemonade pod at `address` has less memory than the engines `listed` in
    /// its `ConfigMap` need, or may still hold one the list dropped, whose answers run on its memory:
    /// either keeps each engine it hasn't loaded from work, as a rollback lists again one Lemonade
    /// kept registered. Returns whether it may hold one the list dropped, as it may until the
    /// gateway has read what it holds, as after the gateway starts.
    pub fn memory_short(&self, address: &str, short: bool, listed: &BTreeSet<String>) -> bool {
        self.read_lemonades(|lemonades| {
            lemonades.memory.insert(address.to_owned(), (short, listed.clone()));
        });
        self.draining(&self.inner.lemonades.borrow(), address, listed)
    }

    /// Records the API server's refusal to resize the memory request of the Lemonade pod at
    /// `address`, in its own words, or `None` once a resize is done. A refusal keeps each engine
    /// the pod hasn't loaded from work, saying why.
    pub fn resize_refused(&self, address: &str, refusal: Option<String>) {
        self.read_lemonades(|lemonades| match refusal {
            Some(why) => {
                lemonades.refused.insert(address.to_owned(), why);
            }
            None => {
                lemonades.refused.remove(address);
            }
        });
    }

    /// Records the kubelet's deferral of the resize of the memory request of the Lemonade pod at
    /// `address`, in its own words, which control took back, or `None` once it asks again. A
    /// deferral keeps each engine the pod hasn't loaded from work, saying why.
    pub fn resize_deferred(&self, address: &str, deferral: Option<String>) {
        self.read_lemonades(|lemonades| match deferral {
            Some(why) => {
                lemonades.deferred.insert(address.to_owned(), why);
            }
            None => {
                lemonades.deferred.remove(address);
            }
        });
    }

    /// Whether the Lemonade pod at `address` may hold an engine `listed` doesn't name: it holds
    /// one, as the gateway last read, or the gateway hasn't read it yet.
    pub(crate) fn draining(&self, lemonades: &Lemonades, address: &str, listed: &BTreeSet<String>) -> bool {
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
        let mut at = lemonades
            .loaded
            .iter()
            .filter(|(endpoint, _)| {
                endpoint
                    .parse::<SocketAddr>()
                    .is_ok_and(|endpoint| endpoint.ip().to_string() == address)
            })
            .peekable();
        at.peek().is_none()
            || at.any(|(_, names)| {
                names
                    .iter()
                    .any(|name| !listed.contains(name) && !models.contains(name))
            })
    }

    /// Stops control's writes of statuses, of agentgateway's configuration, of ended sessions'
    /// deletions, and of the Lemonade pods, for good, while it keeps reading: at the gateway's
    /// SIGTERM, so the pod that replaces it writes alone.
    pub fn stop_writing(&self) {
        self.inner.writes.send_replace(Writes::Stopped);
    }

    /// Waits until control's writers may start: `false` if they never will.
    pub(crate) async fn writing(&self) -> bool {
        let mut writes = self.inner.writes.subscribe();
        writes
            .wait_for(|w| *w != Writes::Held)
            .await
            .is_ok_and(|w| *w == Writes::Live)
    }

    /// Ends once control's writers are stopped.
    pub(crate) fn until_stopped(&self) -> impl Future<Output = ()> + Send + Sync + 'static {
        let mut writes = self.inner.writes.subscribe();
        async move {
            _ = writes.wait_for(|w| *w == Writes::Stopped).await;
        }
    }

    pub(crate) fn live(&self) -> bool {
        *self.inner.writes.borrow() == Writes::Live
    }

    /// Changes each time what control read of the Lemonade pods changes.
    pub(crate) fn lemonades_changed(&self) -> watch::Receiver<Lemonades> {
        self.inner.lemonades.subscribe()
    }

    #[cfg(test)]
    pub(crate) fn failing(&self) -> bool {
        !self.inner.failing.lock().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kube::runtime::reflector;
    use kube::runtime::watcher;
    use kube::{Api, Client, Config};

    use super::{Control, Stores};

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
}
