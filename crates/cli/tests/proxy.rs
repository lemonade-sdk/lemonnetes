//! l8s with a corporate proxy in its environment: it reaches a cluster on this host directly, and
//! another through the proxy.

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("l8s-test-{name}-{}", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A local port nothing listens on.
fn closed_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// `l8s status`'s errors, with the cluster at `server` and `HTTPS_PROXY` at local `proxy`.
fn status(dir: &Path, server: &str, proxy: u16) -> String {
    let kubeconfig = dir.join("kubeconfig");
    fs::write(
        &kubeconfig,
        format!(
            "apiVersion: v1\nkind: Config\nclusters: [{{name: c, cluster: {{server: \"{server}\"}}}}]\nusers: [{{name: u, user: {{token: t}}}}]\ncontexts: [{{name: x, context: {{cluster: c, user: u}}}}]\ncurrent-context: x\n"
        ),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args(["status", "--kubeconfig"])
        .arg(&kubeconfig)
        // Removed before it's set, since Windows' names ignore case, so https_proxy is HTTPS_PROXY there.
        .env_remove("https_proxy")
        .env("HTTPS_PROXY", format!("http://127.0.0.1:{proxy}"))
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("LOCALAPPDATA", dir.join("config"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_cluster_on_this_host_is_reached_directly_and_another_through_the_proxy() {
    let dir = scratch("proxy");
    let unasked = TcpListener::bind("127.0.0.1:0").unwrap();
    unasked.set_nonblocking(true).unwrap();
    let local = status(
        &dir,
        &format!("https://127.0.0.1:{}", closed_port()),
        unasked.local_addr().unwrap().port(),
    );
    assert!(
        local.starts_with("l8s: can't reach the cluster at https://127.0.0.1:"),
        "{local}"
    );
    assert!(
        unasked.accept().is_err(),
        "l8s asked the proxy for a cluster on this host"
    );
    // A proxy that reads what it's asked for, then hangs up.
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = proxy.local_addr().unwrap().port();
    let (sent, asked) = mpsc::channel();
    thread::spawn(move || {
        let (stream, _) = proxy.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        sent.send(line).unwrap();
    });
    let remote = {
        let dir = dir.clone();
        thread::spawn(move || status(&dir, "https://192.0.2.1:6443", port))
    };
    let line = asked
        .recv_timeout(Duration::from_secs(10))
        .expect("l8s didn't ask the proxy for the cluster");
    assert!(line.starts_with("CONNECT 192.0.2.1:6443 "), "{line}");
    remote.join().unwrap();
    fs::remove_dir_all(&dir).unwrap();
}
