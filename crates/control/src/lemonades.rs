//! Each Lemonade pod kept in step with its `ConfigMap` without a restart: an annotation that names
//! the `ConfigMap`'s version, whose change makes the kubelet deliver the new files at once rather
//! than at its next sync, and a memory request resized in place to what the engines listed there
//! need.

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

/// Lemonade's pods and `ConfigMaps`, by the labels the chart gives both.
const LEMONADES: &str = "app.kubernetes.io/name=l8s,app.kubernetes.io/component=lemonade";
/// On a Lemonade pod: the `resourceVersion` of its `ConfigMap` it was last told of.
pub(crate) const DELIVERED: &str = "l8s.lemonade-server.ai/defaults";
/// On a Lemonade `ConfigMap`: the memory request its engines need, in MiB.
pub(crate) const MEMORY: &str = "l8s.lemonade-server.ai/memory-mib";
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
pub(crate) async fn tend(client: Client, namespace: String) {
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
        for pod in pod_store.state() {
            step(&pods, &pod, &config_map_store, &namespace).await;
        }
    }
}

/// Tells `pod` of its `ConfigMap`'s version, and resizes its memory request to the one there.
async fn step(pods: &Api<Pod>, pod: &Pod, config_maps: &Store<ConfigMap>, namespace: &str) {
    if pod.metadata.deletion_timestamp.is_some() {
        return;
    }
    let Some(spec) = &pod.spec else {
        return;
    };
    let Some(config_map) = spec
        .volumes
        .iter()
        .flatten()
        .find(|v| v.name == "defaults")
        .and_then(|v| v.config_map.as_ref())
        .and_then(|c| config_maps.get(&ObjectRef::new(&c.name).within(namespace)))
    else {
        return;
    };
    let name = pod.name_any();
    let version = config_map.resource_version();
    if version.is_some() && pod.annotations().get(DELIVERED) != version.as_ref() {
        let told = json!({"metadata": {"annotations": {DELIVERED: version}}});
        if let Err(error) = pods
            .patch_metadata(&name, &PatchParams::default(), &Patch::Merge(told))
            .await
        {
            tracing::event!(
                tracing::Level::WARN,
                { error.r#type = api_failure(&error), k8s.pod.name = name },
                "telling Lemonade's pod of its ConfigMap failed"
            );
        }
    }
    let Some(wanted) = config_map
        .annotations()
        .get(MEMORY)
        .and_then(|mib| mib.parse().ok())
        .map(quantity)
    else {
        return;
    };
    let requested = spec
        .containers
        .iter()
        .find(|c| c.name == "lemonade")
        .and_then(|c| c.resources.as_ref()?.requests.as_ref()?.get("memory"))
        .map(|q| q.0.as_str());
    if requested == Some(wanted.as_str()) {
        return;
    }
    let resized = json!({"spec": {"containers": [
        {"name": "lemonade", "resources": {"requests": {"memory": wanted}}},
    ]}});
    match pods
        .patch_subresource(
            "resize",
            &name,
            &PatchParams::default(),
            &Patch::Strategic(resized),
        )
        .await
    {
        Ok(_) => tracing::info!(
            k8s.pod.name = name,
            memory = wanted,
            "resized Lemonade's memory request to its engines'"
        ),
        Err(error) => tracing::event!(
            tracing::Level::WARN,
            { error.r#type = api_failure(&error), k8s.pod.name = name },
            "resizing Lemonade's memory request failed"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::quantity;

    #[test]
    fn a_size_is_written_as_the_api_server_writes_it() {
        assert_eq!(quantity(512), "512Mi");
        assert_eq!(quantity(1536), "1536Mi");
        assert_eq!(quantity(2048), "2Gi");
        assert_eq!(quantity(1 << 20), "1Ti");
        assert_eq!(quantity(0), "0");
    }
}
