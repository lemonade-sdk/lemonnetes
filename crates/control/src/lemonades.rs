//! Each Lemonade pod kept in step with its `ConfigMap` without a restart: an annotation that names
//! the `ConfigMap`'s version, whose change makes the kubelet deliver the new files at once rather
//! than at its next sync, a memory request resized in place to what the engines listed there
//! need, and an annotation with the memory the kubelet has given the pod so far, which its
//! registrar waits for before it registers a new engine.

use std::collections::BTreeSet;
use std::pin::pin;
use std::time::Duration;

use futures::{StreamExt, stream};
use k8s_openapi::api::core::v1::{ConfigMap, Pod};
use kube::api::{Patch, PatchParams};
use kube::runtime::reflector::{self, ObjectRef, Store};
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Client, ResourceExt};
use serde_json::json;

use crate::watch::api_failure;
use crate::{Control, MemoryRefusal};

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

/// A memory size in MiB as the API server writes a quantity of it: in the largest binary unit that
/// holds it whole.
pub(crate) fn quantity(mib: u64) -> String {
    match mib {
        0 => "0".to_owned(),
        _ if mib.is_multiple_of(1 << 20) => format!("{}Ti", mib >> 20),
        _ if mib.is_multiple_of(1 << 10) => format!("{}Gi", mib >> 10),
        _ => format!("{mib}Mi"),
    }
}

/// Keeps every Lemonade pod in `namespace` in step with its `ConfigMap`, at each change to either
/// and every `RETRY`. Never ends: a failed watch backs off and starts again.
pub(crate) async fn tend(client: Client, control: Control) {
    // Until every cache has listed, a Node reads as missing, so a refused resize would read as one to ask again.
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
    let mut changes = pin!(stream::select(
        stream::select(pod_changes, config_map_changes),
        ticks,
    ));
    while changes.next().await.is_some() {
        control.lemonade_pods(
            pod_store
                .state()
                .iter()
                .filter_map(|pod| endpoint(pod))
                .collect(),
        );
        for pod in pod_store.state() {
            step(&pods, &pod, &config_map_store, &namespace, &control).await;
        }
    }
}

/// A memory quantity as the API server or the kubelet writes one, in whole MiB, rounded down.
pub(crate) fn mib(quantity: &str) -> Option<u64> {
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
    Some(if address.contains(':') {
        format!("[{address}]:{port}")
    } else {
        format!("{address}:{port}")
    })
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
) {
    if pod.metadata.deletion_timestamp.is_some() {
        return;
    }
    let Some(config_map) =
        defaults_of(pod).and_then(|name| config_maps.get(&ObjectRef::new(name).within(namespace)))
    else {
        return;
    };
    let name = pod.name_any();
    let wanted_mib: Option<u64> = config_map
        .annotations()
        .get(MEMORY)
        .and_then(|mib| mib.parse().ok());
    let wanted = wanted_mib.map(quantity);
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
    if wanted.is_some()
        && let Some(allocated) = allocated
        && pod.annotations().get(ALLOCATED) != Some(&allocated)
    {
        told.insert(ALLOCATED.to_owned(), allocated.into());
    }
    if !told.is_empty() {
        let told = json!({"metadata": {"annotations": told}});
        if let Err(error) = pods
            .patch_metadata(&name, &PatchParams::default(), &Patch::Merge(told))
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
        resize(pods, pod, wanted_mib, draining, control).await;
    }
}

/// Resizes `pod`'s memory request to `wanted_mib`, unless it has that, or holds more while
/// `draining`, or the API server refused that same resize to the same Node.
async fn resize(pods: &Api<Pod>, pod: &Pod, wanted_mib: u64, draining: bool, control: &Control) {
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
    let wanted = quantity(wanted_mib);
    let requested = spec
        .containers
        .iter()
        .find(|c| c.name == "lemonade")
        .and_then(|c| c.resources.as_ref()?.requests.as_ref()?.get("memory"))
        .map(|q| q.0.as_str());
    if requested == Some(wanted.as_str()) {
        control.resize_refused(address, wanted_mib, None);
        return;
    }
    if (draining && requested.and_then(mib) > Some(wanted_mib))
        || !control.may_resize(address, node, wanted_mib)
    {
        return;
    }
    let resized = json!({"spec": {"containers": [
        {"name": "lemonade", "resources": {"requests": {"memory": wanted}}},
    ]}});
    let result = pods
        .patch_subresource(
            "resize",
            &name,
            &PatchParams::default(),
            &Patch::Strategic(resized),
        )
        .await;
    let refused = result.as_ref().err().and_then(refusal);
    if result.is_ok() || refused.is_some() {
        control.resize_refused(address, wanted_mib, refused);
    }
    match (result, refused) {
        (Ok(_), _) => tracing::info!(
            k8s.pod.name = name,
            memory = wanted,
            "resized Lemonade's memory request to its engines'"
        ),
        (Err(_), Some(refused)) => tracing::warn!(
            k8s.pod.name = name,
            k8s.node.name = node,
            needed_mib = refused.needed_mib,
            allocatable_mib = refused.allocatable_mib,
            "Kubernetes refused to resize Lemonade's memory request past its Node's allocatable memory; control asks again once its engines' need or the Node changes"
        ),
        (Err(error), None) => tracing::event!(
            tracing::Level::WARN,
            { error.r#type = api_failure(&error), k8s.pod.name = name },
            "resizing Lemonade's memory request failed"
        ),
    }
}

/// The pod's whole memory request and its Node's allocatable memory, in MiB, from the API
/// server's refusal of a resize past the Node's allocatable memory.
fn refusal(error: &kube::Error) -> Option<MemoryRefusal> {
    let kube::Error::Api(status) = error else {
        return None;
    };
    if status.code != 403 {
        return None;
    }
    let (_, counts) = status
        .message
        .split_once("didn't have enough allocatable resources: memory, ")?;
    let count = |field: &str| {
        counts
            .split(", ")
            .find_map(|c| c.strip_prefix(field))
            .and_then(mib)
    };
    Some(MemoryRefusal {
        needed_mib: count("requested: ")?,
        allocatable_mib: count("allocatable: ")?,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use k8s_openapi::api::core::v1::ConfigMap;
    use serde_json::json;

    use k8s_openapi::api::core::v1::Pod;

    use super::{defaults_of, listed, mib, quantity, refusal};
    use crate::MemoryRefusal;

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
        for name in [
            "lemonade-host-a-defaults",
            "lemonade-host-a-defaults-isolated",
        ] {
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
    fn a_size_is_written_as_the_api_server_writes_it() {
        assert_eq!(quantity(512), "512Mi");
        assert_eq!(quantity(1536), "1536Mi");
        assert_eq!(quantity(2048), "2Gi");
        assert_eq!(quantity(1 << 20), "1Ti");
        assert_eq!(quantity(0), "0");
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

    #[test]
    fn a_resize_past_the_nodes_allocatable_memory_is_read_from_the_api_servers_refusal() {
        let refused = |code: u16, message: &str| {
            kube::Error::Api(Box::new(
                serde_json::from_value(json!({
                    "kind": "Status", "apiVersion": "v1", "status": "Failure",
                    "message": message, "reason": "Forbidden", "code": code,
                }))
                .unwrap(),
            ))
        };
        // As Kubernetes 1.37 refused agent-0's resize on a 16 GB runner.
        assert_eq!(
            refusal(&refused(
                403,
                "pods \"lemonade-k3d-l8s-agent-0-68c444b5b7-5qcvr\" is forbidden: node didn't have enough allocatable resources: memory, requested: 41976594432, allocatable: 17592185856"
            )),
            Some(MemoryRefusal {
                needed_mib: 40032,
                allocatable_mib: 16777
            })
        );
        assert_eq!(
            refusal(&refused(
                403,
                "pods \"lemonade\" is forbidden: ValidatingAdmissionPolicy 'lemonade-lemonade-pods' denied request: control resizes only the lemonade container's memory request"
            )),
            None
        );
        assert_eq!(
            refusal(&refused(
                409,
                "node didn't have enough allocatable resources: memory, requested: 1, allocatable: 0"
            )),
            None
        );
    }
}
