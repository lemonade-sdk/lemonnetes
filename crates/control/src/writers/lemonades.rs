//! Each Lemonade pod kept in step with its `ConfigMap` without a restart: an annotation that names
//! the `ConfigMap`'s version, whose change makes the kubelet deliver the new files at once rather
//! than at its next sync, a memory request resized in place to what the engines listed there
//! need, and an annotation with the memory the kubelet has given the pod so far, which its
//! registrar waits for before it registers a new engine.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::pin::pin;
use std::time::{Duration, Instant};

use futures::{StreamExt, stream};
use k8s_openapi::api::core::v1::{ConfigMap, Pod};
use kube::api::{Patch, PatchParams};
use kube::runtime::reflector::{self, ObjectRef, Store};
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Client, ResourceExt};
use serde_json::json;

use super::FIELD_MANAGER;
use crate::facts::{Control, api_failure};

/// Lemonade's pods and `ConfigMaps`, by the labels the chart gives both.
const LEMONADES: &str = "app.kubernetes.io/name=l8s,app.kubernetes.io/component=lemonade";
/// On a Lemonade pod: the `resourceVersion` of its `ConfigMap` it was last told of.
pub(crate) const DELIVERED: &str = "l8s.lemonade-server.ai/defaults";
/// On a Lemonade `ConfigMap`: the memory request its engines need, in MiB.
pub(crate) const MEMORY: &str = "l8s.lemonade-server.ai/memory-mib";
/// On a Lemonade pod: the memory request its `lemonade` container runs with, in MiB, as the
/// kubelet reports it once a resize is done.
pub(crate) const ALLOCATED: &str = "l8s.lemonade-server.ai/memory-allocated";
/// How often every pod is checked again besides at each change, so a failed write is retried.
const RETRY: Duration = Duration::from_secs(30);

/// Keeps every Lemonade pod in `namespace` in step with its `ConfigMap`, at each change to either
/// and every `RETRY`; while control's writers are held or stopped, it only reads them. Never ends: a
/// failed watch backs off and starts again.
pub(crate) async fn tend(client: Client, control: Control) {
    control.synced().await;
    let namespace = control.namespace().to_owned();
    let pods: Api<Pod> = Api::namespaced(client.clone(), &namespace);
    let config_maps: Api<ConfigMap> = Api::namespaced(client, &namespace);
    let (pod_store, pod_writer) = reflector::store();
    let (config_map_store, config_map_writer) = reflector::store();
    let watched = || watcher::Config::default().labels(LEMONADES);
    let pod_changes = watcher(pods.clone(), watched())
        .default_backoff()
        .reflect(pod_writer)
        .map(|_| ());
    let config_map_changes = watcher(config_maps, watched())
        .default_backoff()
        .reflect(config_map_writer)
        .map(|_| ());
    let ticks = stream::unfold((), |()| async {
        tokio::time::sleep(RETRY).await;
        Some(((), ()))
    });
    let mut changes = pin!(stream::select(stream::select(pod_changes, config_map_changes), ticks,));
    // By pod name, the memory request the kubelet last deferred, in MiB, and when control took it back.
    let mut deferred: BTreeMap<String, (u64, Instant)> = BTreeMap::new();
    while changes.next().await.is_some() {
        control.lemonade_pods(pod_store.state().iter().filter_map(|pod| endpoint(pod)).collect());
        deferred.retain(|name, _| pod_store.state().iter().any(|pod| &pod.name_any() == name));
        for pod in pod_store.state() {
            step(&pods, &pod, &config_map_store, &namespace, &control, &mut deferred).await;
        }
    }
}

/// A memory quantity as the API server or the kubelet writes one, in whole MiB, rounded down.
fn mib(quantity: &str) -> Option<u64> {
    let digits = quantity
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(quantity.len());
    let (number, unit) = quantity.split_at(digits);
    let bytes: f64 = match unit {
        "" => 1.0,
        "Ki" => 1024.0,
        "Mi" => 1024.0 * 1024.0,
        "Gi" => 1024.0 * 1024.0 * 1024.0,
        "Ti" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        _ => return None,
    };
    let value: f64 = number.parse().ok()?;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a pod's memory in MiB is far below 2^52, and never negative"
    )]
    Some((value * bytes / (1024.0 * 1024.0)).floor() as u64)
}

/// The address and port Lemonade answers at in `pod`, as an engine's endpoint names them.
fn endpoint(pod: &Pod) -> Option<String> {
    let address = pod.status.as_ref()?.pod_ip.as_ref()?;
    let port = pod
        .spec
        .as_ref()?
        .containers
        .iter()
        .find(|c| c.name == "lemonade")?
        .ports
        .iter()
        .flatten()
        .find(|p| p.name.as_deref() == Some("http"))?
        .container_port;
    Some(SocketAddr::new(address.parse().ok()?, port.try_into().ok()?).to_string())
}

/// The engines `config_map`'s `engines.txt` lists, the ones its memory request is sized to, by
/// name without Lemonade's `user.`.
fn listed(config_map: &ConfigMap) -> BTreeSet<String> {
    config_map
        .data
        .as_ref()
        .and_then(|data| data.get("engines.txt"))
        .into_iter()
        .flat_map(|engines| engines.lines())
        .filter_map(|line| line.split_whitespace().next())
        .map(|engine| engine.strip_prefix("user.").unwrap_or(engine).to_owned())
        .collect()
}

/// The name of the `ConfigMap` `pod` mounts as its `defaults` volume, whatever it is: the chart
/// names a host's for the GPU isolation its engines need.
pub fn defaults_of(pod: &Pod) -> Option<&str> {
    pod.spec
        .as_ref()?
        .volumes
        .iter()
        .flatten()
        .find(|v| v.name == "defaults")?
        .config_map
        .as_ref()
        .map(|c| c.name.as_str())
        .filter(|name| !name.is_empty())
}

/// Tells `pod` of its `ConfigMap`'s version and of the memory its `lemonade` container runs with,
/// and resizes its memory request to the one its `ConfigMap` names.
async fn step(
    pods: &Api<Pod>,
    pod: &Pod,
    config_maps: &Store<ConfigMap>,
    namespace: &str,
    control: &Control,
    deferred: &mut BTreeMap<String, (u64, Instant)>,
) {
    if pod.metadata.deletion_timestamp.is_some() {
        return;
    }
    let Some(config_map) = defaults_of(pod).and_then(|name| config_maps.get(&ObjectRef::new(name).within(namespace)))
    else {
        return;
    };
    let name = pod.name_any();
    let wanted_mib: Option<u64> = config_map.annotations().get(MEMORY).and_then(|mib| mib.parse().ok());
    let mut told = serde_json::Map::new();
    let version = config_map.resource_version();
    if let Some(version) = version
        && pod.annotations().get(DELIVERED) != Some(&version)
    {
        told.insert(DELIVERED.to_owned(), version.into());
    }
    let allocated_mib = pod
        .status
        .as_ref()
        .and_then(|s| s.container_statuses.as_ref())
        .and_then(|statuses| statuses.iter().find(|c| c.name == "lemonade"))
        .and_then(|c| c.resources.as_ref()?.requests.as_ref()?.get("memory"))
        .and_then(|q| mib(&q.0));
    let allocated = allocated_mib.map(|mib| mib.to_string());
    // Control's readiness keeps an engine this pod hasn't loaded from work while the pod has less
    // memory than its engines need, and the pod's request shrinks only once the engines its
    // `ConfigMap` no longer lists have unloaded.
    let mut draining = false;
    if let Some(address) = pod.status.as_ref().and_then(|s| s.pod_ip.as_ref()) {
        let short = wanted_mib.is_some_and(|w| allocated_mib.unwrap_or(0) < w);
        draining = control.memory_short(address, short, &listed(&config_map));
    }
    if wanted_mib.is_some()
        && let Some(allocated) = allocated
        && pod.annotations().get(ALLOCATED) != Some(&allocated)
    {
        told.insert(ALLOCATED.to_owned(), allocated.into());
    }
    if !told.is_empty() && control.live() {
        let told = json!({"metadata": {"annotations": told}});
        if let Err(error) = pods
            .patch_metadata(
                &name,
                &PatchParams {
                    field_manager: Some(FIELD_MANAGER.to_owned()),
                    ..PatchParams::default()
                },
                &Patch::Merge(told),
            )
            .await
        {
            tracing::event!(
                tracing::Level::WARN,
                { error.r#type = api_failure(&error), k8s.pod.name = name },
                "telling Lemonade's pod of its ConfigMap or its memory failed"
            );
        }
    }
    if let Some(wanted_mib) = wanted_mib {
        resize(pods, pod, wanted_mib, allocated_mib, draining, control, deferred).await;
    }
}

/// Resizes `pod`'s memory request to `wanted_mib`, unless it has that, or holds more while
/// `draining`; asks for its `allocated_mib` again if the kubelet defers it, as a pending resize
/// holds the node's memory from new pods, and for `wanted_mib` again at the next pass.
async fn resize(
    pods: &Api<Pod>,
    pod: &Pod,
    wanted_mib: u64,
    allocated_mib: Option<u64>,
    draining: bool,
    control: &Control,
    deferred: &mut BTreeMap<String, (u64, Instant)>,
) {
    let Some(spec) = &pod.spec else {
        return;
    };
    // Only a pod with an address, where readiness reads a refusal, so control records each one.
    let (Some(address), Some(node)) = (
        pod.status.as_ref().and_then(|s| s.pod_ip.as_deref()),
        spec.node_name.as_deref(),
    ) else {
        return;
    };
    let name = pod.name_any();
    let requested = spec
        .containers
        .iter()
        .find(|c| c.name == "lemonade")
        .and_then(|c| c.resources.as_ref()?.requests.as_ref()?.get("memory"))
        .and_then(|q| mib(&q.0));
    let why = deferral(pod);
    match next_resize(
        requested,
        wanted_mib,
        allocated_mib,
        why.is_some(),
        deferred.get(&name),
        draining,
        Instant::now(),
    ) {
        NextResize::Done => {
            control.resize_refused(address, None);
            control.resize_deferred(address, None);
            deferred.remove(&name);
            return;
        }
        NextResize::Wait => return,
        NextResize::TakeBack(allocated_mib) => {
            control.resize_refused(address, None);
            if control.live() && patch_memory(pods, &name, allocated_mib).await.is_ok() {
                if deferred.get(&name).map(|(mib, _)| *mib) != Some(wanted_mib) {
                    tracing::warn!(
                        k8s.pod.name = name,
                        k8s.node.name = node,
                        memory = format!("{wanted_mib}Mi"),
                        "the kubelet deferred Lemonade's memory request, which holds the node's memory from new pods while it waits, so control asked for its current memory again; control asks again every 30 s"
                    );
                }
                control.resize_deferred(address, why);
                deferred.insert(name, (wanted_mib, Instant::now()));
            }
            return;
        }
        NextResize::Ask if !control.live() => return,
        NextResize::Ask => {}
    }
    control.resize_deferred(address, None);
    let wanted = format!("{wanted_mib}Mi");
    match patch_memory(pods, &name, wanted_mib).await {
        Ok(_) => {
            control.resize_refused(address, None);
            tracing::info!(
                k8s.pod.name = name,
                memory = wanted,
                "resized Lemonade's memory request to its engines'"
            );
        }
        // Its message names the pod and the memory, never a person.
        Err(kube::Error::Api(status)) if status.code == 403 => {
            tracing::warn!(
                k8s.pod.name = name,
                k8s.node.name = node,
                memory = wanted,
                "Kubernetes refused to resize Lemonade's memory request; control asks again within 30 s"
            );
            control.resize_refused(address, Some(status.message));
        }
        Err(error) => tracing::event!(
            tracing::Level::WARN,
            { error.r#type = api_failure(&error), k8s.pod.name = name },
            "resizing Lemonade's memory request failed"
        ),
    }
}

/// What control does next about a Lemonade pod's memory request.
#[derive(Debug, PartialEq, Eq)]
enum NextResize {
    /// It's the engines', and the kubelet hasn't deferred it: forget any deferral.
    Done,
    /// Leave it: a draining pod keeps more, or control took back this request less than `RETRY` ago.
    Wait,
    /// The kubelet deferred the engines' request: ask for the memory the pod has, in MiB, again.
    TakeBack(u64),
    /// Ask for the engines' memory.
    Ask,
}

/// The next step for a pod whose memory request is `requested`, whose engines need `wanted`, which
/// the kubelet has given `allocated`, all in MiB, with its resize `deferred` now, and `last` the
/// request the kubelet last deferred and when control took it back, at `now`. A deferred request is
/// asked for again at most every `RETRY`, as each take-back changes the pod, which starts a pass.
fn next_resize(
    requested: Option<u64>,
    wanted: u64,
    allocated: Option<u64>,
    deferred: bool,
    last: Option<&(u64, Instant)>,
    draining: bool,
    now: Instant,
) -> NextResize {
    if requested == Some(wanted) {
        return match (deferred, allocated) {
            (false, _) => NextResize::Done,
            (true, Some(allocated)) => NextResize::TakeBack(allocated),
            (true, None) => NextResize::Wait,
        };
    }
    let lately = last.is_some_and(|(mib, at)| *mib == wanted && now.duration_since(*at) < RETRY);
    if draining && requested > Some(wanted) || lately {
        NextResize::Wait
    } else {
        NextResize::Ask
    }
}

/// Sets the memory request of `name`'s `lemonade` container to `mib`, in place.
async fn patch_memory(pods: &Api<Pod>, name: &str, mib: u64) -> Result<Pod, kube::Error> {
    let resized = json!({"spec": {"containers": [
        {"name": "lemonade", "resources": {"requests": {"memory": format!("{mib}Mi")}}},
    ]}});
    pods.patch_subresource(
        "resize",
        name,
        &PatchParams {
            field_manager: Some(FIELD_MANAGER.to_owned()),
            ..PatchParams::default()
        },
        &Patch::Strategic(resized),
    )
    .await
}

/// The kubelet's message, if it has deferred `pod`'s resize, as for memory other pods use.
fn deferral(pod: &Pod) -> Option<String> {
    pod.status
        .as_ref()?
        .conditions
        .as_ref()?
        .iter()
        .find(|c| c.type_ == "PodResizePending" && c.reason.as_deref() == Some("Deferred"))
        .map(|c| c.message.clone().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use k8s_openapi::api::core::v1::ConfigMap;
    use serde_json::json;

    use k8s_openapi::api::core::v1::Pod;

    use super::{NextResize, defaults_of, deferral, listed, mib, next_resize};

    #[test]
    fn a_deferred_resize_is_taken_back_to_the_memory_the_pod_has() {
        // As the kubelet deferred 5319Mi on an 8 GiB node, which had given the pod 3098Mi.
        assert_eq!(
            next_resize(
                Some(5319),
                5319,
                Some(3098),
                true,
                None,
                false,
                std::time::Instant::now()
            ),
            NextResize::TakeBack(3098)
        );
        assert_eq!(
            next_resize(Some(5319), 5319, None, true, None, false, std::time::Instant::now()),
            NextResize::Wait
        );
        assert_eq!(
            next_resize(
                Some(5319),
                5319,
                Some(5319),
                false,
                None,
                false,
                std::time::Instant::now()
            ),
            NextResize::Done
        );
    }

    #[test]
    fn control_asks_again_for_deferred_memory_at_most_every_30_s_whatever_starts_its_pass() {
        let at = std::time::Instant::now();
        let last = (5319, at);
        let after = |seconds| at + std::time::Duration::from_secs(seconds);
        // The take-back's own patch changes the pod, whose watch starts a pass at once.
        assert_eq!(
            next_resize(Some(3098), 5319, Some(3098), false, Some(&last), false, after(1)),
            NextResize::Wait
        );
        assert_eq!(
            next_resize(Some(3098), 5319, Some(3098), false, Some(&last), false, after(29)),
            NextResize::Wait
        );
        assert_eq!(
            next_resize(Some(3098), 5319, Some(3098), false, Some(&last), false, after(30)),
            NextResize::Ask
        );
        assert_eq!(
            next_resize(Some(3098), 4200, Some(3098), false, Some(&last), false, after(1)),
            NextResize::Ask,
            "other engines' memory is asked for at once"
        );
    }

    #[test]
    fn a_resize_counts_as_deferred_only_when_the_kubelet_says_so() {
        let pod = |reason: &str| -> Pod {
            serde_json::from_value(json!({"status": {"conditions": [{
                "type": "PodResizePending", "status": "True", "reason": reason,
                "message": "Node didn't have enough resource: memory, requested: 15164506112, used: 3032481792, capacity: 16760324096",
            }]}}))
            .unwrap()
        };
        assert_eq!(
            deferral(&pod("Deferred")).as_deref(),
            Some(
                "Node didn't have enough resource: memory, requested: 15164506112, used: 3032481792, capacity: 16760324096"
            )
        );
        assert_eq!(deferral(&pod("Infeasible")), None);
        assert_eq!(deferral(&Pod::default()), None);
    }

    #[test]
    fn the_engines_a_config_map_lists_are_its_engines_txt_s_first_words_without_user() {
        let config_map = |engines: Option<&str>| ConfigMap {
            data: engines.map(|e| BTreeMap::from([("engines.txt".to_owned(), e.to_owned())])),
            ..ConfigMap::default()
        };
        assert_eq!(
            listed(&config_map(Some(
                "user.lemonade-finance-2 engine-0.json user.Qwen3-0.6B model-0.json\n"
            ))),
            BTreeSet::from(["lemonade-finance-2".to_owned()])
        );
        assert_eq!(listed(&config_map(None)), BTreeSet::new());
    }

    #[test]
    fn a_pod_s_config_map_is_found_by_its_defaults_volume_whatever_the_chart_names_it() {
        for name in ["lemonade-host-a-defaults", "lemonade-host-a-defaults-isolated"] {
            let pod: Pod = serde_json::from_value(json!({"spec": {"containers": [], "volumes": [
                {"name": "registry-ca", "configMap": {"name": "l8s-registry-ca"}},
                {"name": "defaults", "configMap": {"name": name}},
                {"name": "config", "emptyDir": {}},
            ]}}))
            .unwrap();
            assert_eq!(defaults_of(&pod), Some(name));
        }
        assert_eq!(defaults_of(&Pod::default()), None);
        let unnamed: Pod = serde_json::from_value(json!({"spec": {"containers": [], "volumes": [
            {"name": "defaults", "configMap": {"name": ""}},
        ]}}))
        .unwrap();
        assert_eq!(defaults_of(&unnamed), None);
    }

    #[test]
    fn a_memory_quantity_is_read_in_whole_mib_in_each_form_a_status_may_give() {
        for (written, read) in [
            ("512Mi", Some(512)),
            ("2Gi", Some(2048)),
            ("1Ti", Some(1 << 20)),
            ("1536Mi", Some(1536)),
            ("1.5Gi", Some(1536)),
            ("536870912", Some(512)),
            ("1048576Ki", Some(1024)),
            ("1G", Some(953)),
            ("0", Some(0)),
            ("lots", None),
            ("1Xi", None),
        ] {
            assert_eq!(mib(written), read, "{written}");
        }
    }
}
