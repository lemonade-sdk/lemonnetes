//! l8s with no cluster to reach, or one that doesn't answer: it says which, and what to do, at once.

use std::fs;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn a_missing_or_unreachable_cluster_is_named_with_what_to_do() {
    let dir = std::env::temp_dir().join(format!("l8s-test-no-cluster-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let l8s = |kubeconfig: &std::path::Path| {
        let started = Instant::now();
        let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
            .args(["user", "list"])
            .env("KUBECONFIG", kubeconfig)
            .env_remove("L8S_KUBECONFIG")
            .env("HOME", &dir)
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_CACHE_HOME", dir.join("cache"))
            .env("LOCALAPPDATA", dir.join("config"))
            .env_remove("KUBERNETES_SERVICE_HOST")
            .output()
            .unwrap();
        (String::from_utf8_lossy(&output.stderr).into_owned(), started.elapsed())
    };
    let (missing, _) = l8s(&dir.join("none"));
    let refusing = dir.join("refusing");
    fs::write(
        &refusing,
        "apiVersion: v1\nkind: Config\nclusters: [{name: c, cluster: {server: \"https://127.0.0.1:1\"}}]\nusers: [{name: u, user: {token: t}}]\ncontexts: [{name: x, context: {cluster: c, user: u}}]\ncurrent-context: x\n",
    )
    .unwrap();
    let (unreachable, took) = l8s(&refusing);
    fs::remove_dir_all(&dir).unwrap();
    assert!(
        missing.starts_with("l8s: no cluster to reach: l8s install sets one up, or name one with --kubeconfig"),
        "{missing}"
    );
    assert!(
        unreachable.starts_with("l8s: can't reach the cluster at https://127.0.0.1:1/"),
        "{unreachable}"
    );
    assert!(unreachable.contains("refused"), "{unreachable}");
    assert!(took < Duration::from_secs(10), "{took:?}");
}

#[test]
fn status_exits_2_when_it_can_t_read_the_cluster_and_1_only_when_not_ready() {
    let dir = std::env::temp_dir().join(format!("l8s-test-status-code-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .arg("status")
        .env("KUBECONFIG", dir.join("none"))
        .env_remove("L8S_KUBECONFIG")
        .env("HOME", &dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("LOCALAPPDATA", dir.join("config"))
        .env_remove("KUBERNETES_SERVICE_HOST")
        .output()
        .unwrap();
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn models_add_names_a_missing_cluster_before_it_runs_helm() {
    let dir = std::env::temp_dir().join(format!("l8s-test-add-no-cluster-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args(["models", "add", "Qwen3-0.6B-GGUF"])
        .env("KUBECONFIG", dir.join("none"))
        .env_remove("L8S_KUBECONFIG")
        .env("L8S_HELM", dir.join("no-helm"))
        .env("HOME", &dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("LOCALAPPDATA", dir.join("config"))
        .env_remove("KUBERNETES_SERVICE_HOST")
        .output()
        .unwrap();
    fs::remove_dir_all(&dir).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("l8s: no cluster to reach: l8s install sets one up, or name one with --kubeconfig"),
        "{stderr}"
    );
}
