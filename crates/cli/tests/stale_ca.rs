//! A certificate path left in the environment by an earlier `l8s env`.

use std::fs;
use std::process::Command;

#[test]
fn an_exported_l8s_ca_doesnt_stop_env_from_reading_the_gateway_s_certificate() {
    let dir = std::env::temp_dir().join(format!("l8s-test-stale-ca-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let kubeconfig = dir.join("kubeconfig");
    fs::write(
        &kubeconfig,
        "apiVersion: v1\nkind: Config\nclusters: [{name: c, cluster: {server: \"https://127.0.0.1:1\"}}]\nusers: [{name: u, user: {token: t}}]\ncontexts: [{name: x, context: {cluster: c, user: u}}]\ncurrent-context: x\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args([
            "env",
            "--shell",
            "sh",
            "--gateway-url",
            "https://192.0.2.10:13308/v1",
        ])
        .env("L8S_KUBECONFIG", &kubeconfig)
        .env("L8S_CA", dir.join("stale.pem"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("LOCALAPPDATA", dir.join("config"))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    // It went to the cluster for the gateway's certificate, never to L8S_CA's file.
    assert!(stderr.contains("can't reach the cluster at"), "{stderr}");
    fs::remove_dir_all(&dir).unwrap();
}
