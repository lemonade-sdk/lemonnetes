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

/// Settings from `flags` alone, with alice's directories.
pub(crate) fn alice(flags: crate::config::Flags) -> crate::config::Settings {
    settings(flags, "/home/alice/.config/l8s", "/home/alice/.cache/l8s")
}
