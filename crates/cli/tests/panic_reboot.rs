//! `--no-panic-reboot` reaches the plans `l8s install` and `l8s join` print, and its absence keeps
//! K3s's CIS kernel settings.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("l8s-test-{name}-{}", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Whether this host has what a test `needs`, which CI's runner always has.
fn runs_here(needs: &str, here: bool) -> bool {
    if !here {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI's runner lacks what this test needs: {needs}"
        );
        eprintln!("skipped: this test needs {needs}");
    }
    here
}

fn systemd() -> bool {
    Path::new("/run/systemd/system").exists()
}

fn dry_run(dir: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args(args)
        .arg("--dry-run")
        .env("USER", "alice")
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env_remove("KUBECONFIG")
        .env_remove("L8S_KUBECONFIG")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn assert_hangs(plan: &str, hang: bool) {
    assert_eq!(
        plan.contains("sudo systemctl enable l8s-no-panic-reboot.service"),
        hang,
        "{plan}"
    );
    assert_eq!(plan.contains("--protect-kernel-defaults"), !hang, "{plan}");
    assert_eq!(
        plan.contains("sudo sysctl -p /etc/sysctl.d/90-kubelet.conf"),
        !hang,
        "{plan}"
    );
}

#[test]
fn install_takes_no_panic_reboot() {
    if !runs_here("systemd", systemd()) {
        return;
    }
    let dir = scratch("install-panic");
    let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes");
    let chart = chart.to_str().unwrap();
    for hang in [false, true] {
        let mut args = vec!["install", "--cpu", "--chart", chart];
        if hang {
            args.push("--no-panic-reboot");
        }
        assert_hangs(&dry_run(&dir, &args), hang);
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn join_takes_no_panic_reboot() {
    // As NewHost::this looks for K3s.
    if !runs_here(
        "a host with systemd and without K3s",
        systemd()
            && !Path::new("/var/lib/rancher/k3s").exists()
            && !Path::new("/usr/local/bin/k3s").exists(),
    ) {
        return;
    }
    let dir = scratch("join-panic");
    let token = dir.join("join-token");
    fs::write(
        &token,
        serde_json::json!({
            "registry": "server.example.lan:30500",
            "k3s": "v1.37.2+k3s1",
            "token": format!("K10{}::abcdef.0123456789abcdef", "0a".repeat(32)),
            "registryCa": include_str!("fixtures/gateway.pem"),
            "onK3sNetworks": true,
        })
        .to_string(),
    )
    .unwrap();
    let token = token.to_str().unwrap();
    for hang in [false, true] {
        let mut args = vec!["join", "--name", "host-2", "--token-file", token];
        if hang {
            args.push("--no-panic-reboot");
        }
        let plan = dry_run(&dir, &args);
        assert_hangs(&plan, hang);
        assert!(plan.contains("agent --node-name=host-2"), "{plan}");
    }
    fs::remove_dir_all(&dir).unwrap();
}
