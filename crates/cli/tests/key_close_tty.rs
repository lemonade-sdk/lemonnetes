//! `l8s key close` on a terminal asks for the key, and never shows it.
#![cfg(target_os = "linux")]

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn key_close_on_a_terminal_asks_for_the_key_and_never_echoes_it() {
    let dir = std::env::temp_dir().join(format!("l8s-test-close-tty-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let kubeconfig = dir.join("kubeconfig");
    fs::write(
        &kubeconfig,
        "apiVersion: v1\nkind: Config\nclusters: [{name: c, cluster: {server: \"https://127.0.0.1:1\"}}]\nusers: [{name: u, user: {token: t}}]\ncontexts: [{name: x, context: {cluster: c, user: u}}]\ncurrent-context: x\n",
    )
    .unwrap();
    // script(1) runs l8s on a pseudo-terminal, which echoes what it's sent unless l8s turns that off.
    let mut child = Command::new("script")
        .args([
            "-qfec",
            &format!("{} key close", env!("CARGO_BIN_EXE_l8s")),
            "/dev/null",
        ])
        .env("L8S_KUBECONFIG", &kubeconfig)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));
    let mut typed = child.stdin.take().unwrap();
    let _ = typed.write_all(b"l8s-not-a-real-key-0123\r");
    // script(1) ends its terminal at its input's end, so the input stays open while l8s reads.
    std::thread::sleep(std::time::Duration::from_secs(3));
    drop(typed);
    let output = child.wait_with_output().unwrap();
    fs::remove_dir_all(&dir).unwrap();
    let shown = String::from_utf8_lossy(&output.stdout);
    assert!(shown.contains("Paste the key to close"), "{shown}");
    assert!(!shown.contains("l8s-not-a-real-key"), "{shown}");
    // It read the key, then went to the cluster to close it.
    assert!(shown.contains("can't reach the cluster"), "{shown}");
}
