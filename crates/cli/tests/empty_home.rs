//! l8s with no home directory to infer a kubeconfig from, as on a host where only `l8s install`
//! has left one.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("l8s-test-{name}-{}", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(dir.join("config/l8s")).unwrap();
    dir
}

#[test]
fn the_kubeconfig_install_records_is_used_without_a_home_directory() {
    let dir = scratch("empty-home");
    let kubeconfig = dir.join("config/l8s/kubeconfig");
    fs::write(
        &kubeconfig,
        "apiVersion: v1\nkind: Config\nclusters: [{name: c, cluster: {server: \"https://127.0.0.1:1\"}}]\nusers: [{name: u, user: {token: t}}]\ncontexts: [{name: x, context: {cluster: c, user: u}}]\ncurrent-context: x\n",
    )
    .unwrap();
    fs::write(
        dir.join("config/l8s/config.json"),
        serde_json::json!({"kubeconfig": kubeconfig}).to_string(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .arg("status")
        .env("HOME", "")
        .env("USERPROFILE", "")
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("LOCALAPPDATA", dir.join("config"))
        .env_remove("KUBECONFIG")
        .env_remove("L8S_KUBECONFIG")
        .env_remove("L8S_CONTEXT")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.starts_with("l8s: can't reach the cluster at https://127.0.0.1:1/"),
        "{stderr}"
    );
    fs::remove_dir_all(&dir).unwrap();
}
