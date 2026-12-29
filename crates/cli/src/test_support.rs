//! Shared by tests, across modules, that fork a subprocess.
//!
//! Linux denies writing to a file that's being executed, and denies executing a file that's open
//! for writing, both by inode, regardless of path or which thread opened it. `fork` copies a
//! thread's whole file descriptor table, so if one test's script is mid-write when an unrelated
//! test forks for its own, unrelated exec, the forked child carries a duplicate of that write
//! descriptor until its own exec closes it, and the writer's later attempt to exec its own script
//! can race against that and fail with ETXTBSY. `FORK` makes every such write and every such fork
//! across the test binary mutually exclusive, so the two can never overlap.

#![cfg(test)]

use std::sync::Mutex;

pub(crate) static FORK: Mutex<()> = Mutex::new(());

/// l8s's pinned Helm, in the user's own l8s cache, fetched there once, for tests that run real Helm.
pub(crate) fn helm() -> std::path::PathBuf {
    static FETCHED: Mutex<()> = Mutex::new(());
    let _once = FETCHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = crate::cluster::helm::helm_path(&crate::config::Dirs::of_user().unwrap().cache);
    crate::cluster::helm::fetch_helm(&path).unwrap();
    path
}

/// A client of the test cluster `L8S_KUBECONFIG` names.
pub(crate) async fn test_cluster() -> kube::Client {
    let path = std::env::var("L8S_KUBECONFIG")
        .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
    let config = kube::Config::from_custom_kubeconfig(
        kube::config::Kubeconfig::read_from(&path).unwrap(),
        &kube::config::KubeConfigOptions::default(),
    )
    .await
    .unwrap();
    kube::Client::try_from(config).unwrap()
}

/// Settings from `flags` alone, with l8s's directories at `config` and `cache`.
pub(crate) fn settings(
    flags: crate::config::Flags,
    config: impl Into<std::path::PathBuf>,
    cache: impl Into<std::path::PathBuf>,
) -> crate::config::Settings {
    let dirs = crate::config::Dirs {
        config: config.into(),
        cache: cache.into(),
    };
    crate::config::Settings::resolve(flags, crate::config::File::default(), dirs)
}

/// Settings from `flags` alone, with alice's Linux directories and Helm, on every OS.
pub(crate) fn alice(flags: crate::config::Flags) -> crate::config::Settings {
    let helm = format!(
        "/home/alice/.cache/l8s/helm-{}/helm",
        crate::cluster::helm::HELM_VERSION
    );
    crate::config::Settings {
        helm: helm.into(),
        ..settings(flags, "/home/alice/.config/l8s", "/home/alice/.cache/l8s")
    }
}

/// A `ModelDeployment`, `name`, on Node `node`, of Model `model`, trusted for `trusted_for`, with
/// `conditions`.
pub(crate) fn engine(
    name: &str,
    node: &str,
    model: &str,
    trusted_for: &[&str],
    conditions: &[serde_json::Value],
) -> control::crd::ModelDeployment {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
        "kind": "ModelDeployment",
        "metadata": {"name": name},
        "spec": {"nodeName": node, "modelName": model, "trustedFor": trusted_for, "engineService": {"name": "lemonade"}},
        "status": {"conditions": conditions}
    }))
    .unwrap()
}

/// Model `qwen-model`, served as `served_as`, approved for `approved_for`.
pub(crate) fn model(served_as: &str, approved_for: &[&str]) -> control::crd::Model {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
        "kind": "Model",
        "metadata": {"name": "qwen-model"},
        "spec": {"name": served_as, "recipe": "llamacpp", "checkpoints": [], "approvedFor": approved_for}
    }))
    .unwrap()
}

/// Node `name`, an amd64 Linux one on `kernel`, allocating `allocatable` of memory.
pub(crate) fn node(
    name: &str,
    kernel: &str,
    allocatable: &str,
) -> k8s_openapi::api::core::v1::Node {
    serde_json::from_value(serde_json::json!({
        "metadata": {"name": name, "labels": {"kubernetes.io/arch": "amd64"}},
        "status": {
            "allocatable": {"memory": allocatable},
            "nodeInfo": {
                "kernelVersion": kernel, "architecture": "amd64", "bootID": "", "containerRuntimeVersion": "",
                "kubeProxyVersion": "", "kubeletVersion": "", "machineID": "", "operatingSystem": "linux",
                "osImage": "", "systemUUID": ""
            }
        }
    }))
    .unwrap()
}
