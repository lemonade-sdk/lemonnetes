//! `l8s forward`, which listens on a port of this host.

use std::fs;
use std::net::TcpListener;
use std::process::Command;

#[test]
fn a_dry_run_forwards_nothing_and_takes_no_port() {
    let dir = std::env::temp_dir().join(format!("l8s-test-forward-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let kubeconfig = dir.join("kubeconfig");
    fs::write(
        &kubeconfig,
        "apiVersion: v1\nkind: Config\nclusters: [{name: c, cluster: {server: \"https://127.0.0.1:1\"}}]\nusers: [{name: u, user: {token: t}}]\ncontexts: [{name: x, context: {cluster: c, user: u}}]\ncurrent-context: x\n",
    )
    .unwrap();
    let held = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port().to_string();
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args(["forward", "--dry-run", "--port", &port])
        .env("L8S_KUBECONFIG", &kubeconfig)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("LOCALAPPDATA", dir.join("config"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("would forward"));
    fs::remove_dir_all(&dir).unwrap();
}
