//! The plans `l8s install` and `l8s join` print: `--no-panic-reboot` reaches them, and its absence
//! keeps K3s's CIS kernel settings; `--no-gpu-isolation` reaches the install; the shell's proxy
//! reaches K3s and the chart's Jobs, with its password hidden.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

const SYSTEMD: &str = "/run/systemd/system";
const PROXY: &str = "http://u:pw@10.1.2.3:3128";
const PROXY_SHOWN: &str = "HTTPS_PROXY=http://***@10.1.2.3:3128, NO_PROXY=localhost,127.0.0.0/8,::1,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,198.18.0.0/15,.svc,.cluster.local";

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

/// Whether `l8s join` plans here: with systemd, and without K3s, as `NewHost::this` looks for it.
fn joins_here() -> bool {
    runs_here(
        "a host with systemd and without K3s",
        Path::new(SYSTEMD).exists()
            && !Path::new("/var/lib/rancher/k3s").exists()
            && !Path::new("/usr/local/bin/k3s").exists(),
    )
}

/// The plan `args` print with `--dry-run`, with `proxy` as `HTTPS_PROXY`, and no other proxy.
fn dry_run(dir: &Path, args: &[&str], proxy: Option<&str>) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_l8s"));
    command
        .args(args)
        .arg("--dry-run")
        .env("USER", "alice")
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env_remove("KUBECONFIG")
        .env_remove("L8S_KUBECONFIG");
    for name in ["HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY"] {
        command.env_remove(name).env_remove(name.to_lowercase());
    }
    if let Some(proxy) = proxy {
        command.env("HTTPS_PROXY", proxy);
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

/// Plans as on a host whose K3s, if any, an earlier `l8s install` created.
fn install(dir: &Path, flags: &[&str], proxy: Option<&str>) -> String {
    let config = dir.join("config/l8s");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("config.json"), r#"{"k3s": "created"}"#).unwrap();
    let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes");
    let mut args = vec![
        "install",
        "--cpu",
        "--model",
        "Qwen3-0.6B-GGUF",
        "--chart",
        chart.to_str().unwrap(),
    ];
    args.extend(flags);
    dry_run(dir, &args, proxy)
}

fn join(dir: &Path, flags: &[&str], proxy: Option<&str>) -> String {
    let token = dir.join("join-token");
    fs::write(
        &token,
        json!({
            "registry": "server.example.lan:30050",
            "k3s": "v1.37.2+k3s1",
            "token": format!("K10{}::abcdef.0123456789abcdef", "0a".repeat(32)),
            "registryCa": include_str!("fixtures/gateway.pem"),
            "onK3sNetworks": true,
            "joinId": "01234567890123456789012345678901",
        })
        .to_string(),
    )
    .unwrap();
    let mut args = vec!["join", "--name", "host-2", "--token-file", token.to_str().unwrap()];
    args.extend(flags);
    dry_run(dir, &args, proxy)
}

fn assert_hangs(plan: &str, hang: bool) {
    assert_eq!(
        plan.contains("sudo systemctl enable l8s-no-panic-reboot.service"),
        hang,
        "{plan}"
    );
    assert_eq!(
        plan.contains("sudo systemctl disable --now l8s-no-panic-reboot.service"),
        !hang && Path::new("/etc/systemd/system/l8s-no-panic-reboot.service").exists(),
        "{plan}"
    );
}

/// K3s's installer, in `plan`, reads the proxy from a file only root reads, which the plan shows
/// as `shown`.
fn assert_k3s_proxied(plan: &str, shown: &str) {
    assert!(!plan.contains("u:pw"), "{plan}");
    assert!(
        plan.contains(&format!(
            "[sudo]  sudo install -D -m 0600 /dev/stdin /etc/rancher/k3s/l8s-proxy.env < [the proxy for K3s: {shown}]\n"
        )),
        "{plan}"
    );
}

/// Helm reads the chart's proxy values, without the password, which a Secret holds.
fn assert_chart_proxied(plan: &str) {
    assert!(!plan.contains("u:pw"), "{plan}");
    let (path, values) = plan
        .lines()
        .find_map(|line| {
            line.strip_prefix("  [write] ")?
                .split_once(": ")
                .filter(|(path, _)| path.ends_with("/proxy-values.json"))
        })
        .unwrap_or_else(|| panic!("no proxy values: {plan}"));
    assert_eq!(
        serde_json::from_str::<Value>(values).unwrap()["proxy"],
        json!({
            "https": "http://10.1.2.3:3128",
            "existingSecret": "l8s-proxy",
            "noProxy": [],
            "cidrs": ["10.1.2.3/32"],
        })
    );
    assert!(
        plan.contains("[kube]  apply Secret lemonade/l8s-proxy, holding the proxy's URL"),
        "{plan}"
    );
    assert!(
        plan.lines().any(|line| line.starts_with("  [helm]  ")
            && line.contains("/helm upgrade --install ")
            && line.contains(&format!(" -f {path} "))),
        "{plan}"
    );
}

#[test]
fn install_takes_no_panic_reboot() {
    if !runs_here("systemd", Path::new(SYSTEMD).exists()) {
        return;
    }
    let dir = scratch("install-panic");
    for hang in [false, true] {
        let flags: &[&str] = if hang { &["--no-panic-reboot"] } else { &[] };
        assert_hangs(&install(&dir, flags, None), hang);
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn join_takes_no_panic_reboot() {
    if !joins_here() {
        return;
    }
    let dir = scratch("join-panic");
    for hang in [false, true] {
        let flags: &[&str] = if hang { &["--no-panic-reboot"] } else { &[] };
        let plan = join(&dir, flags, None);
        assert_hangs(&plan, hang);
        assert!(plan.contains("agent --node-name=host-2"), "{plan}");
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn install_takes_no_gpu_isolation() {
    let dir = scratch("install-gpu-isolation");
    let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes");
    let args = ["install", "--no-k3s", "--cpu", "--chart", chart.to_str().unwrap()];
    dry_run(&dir, &args, None);
    let refused = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args(args)
        .args(["--no-gpu-isolation", "--dry-run"])
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env_remove("KUBECONFIG")
        .env_remove("L8S_KUBECONFIG")
        .output()
        .unwrap();
    // Without K3s, on any host, the flag has nothing to set up.
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr),
        "l8s: --no-gpu-isolation sets up amdgpu on the Linux host l8s installs K3s on, and this install runs none\n"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn install_passes_the_shell_s_proxy_to_k3s_and_the_chart() {
    let dir = scratch("install-proxy");
    let plan = install(&dir, &["--no-k3s"], Some(PROXY));
    assert!(!plan.contains("l8s-proxy.env"), "{plan}");
    assert_chart_proxied(&plan);
    if runs_here("systemd", Path::new(SYSTEMD).exists()) {
        // The registry's host, which K3s reaches directly, as a joined host does the server.
        let plan = install(&dir, &["--registry-host", "server.example.lan"], Some(PROXY));
        assert_k3s_proxied(&plan, &format!("{PROXY_SHOWN},server.example.lan"));
        assert_chart_proxied(&plan);
        let plan = install(&dir, &[], None);
        assert!(!plan.contains("l8s-proxy"), "{plan}");
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn install_passes_trust_ca_s_certificates_to_the_chart_without_printing_them() {
    let dir = scratch("install-trust-ca");
    let pem = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gateway.pem");
    let plan = install(&dir, &["--no-k3s", "--trust-ca", pem.to_str().unwrap()], None);
    assert!(!plan.contains("BEGIN CERTIFICATE"), "{plan}");
    let (path, shown) = plan
        .lines()
        .find_map(|line| {
            line.strip_prefix("  [write] ")?
                .split_once(": ")
                .filter(|(path, _)| path.ends_with("/trusted-cas.lemonade.lemonade.json"))
        })
        .unwrap_or_else(|| panic!("no values for the CAs: {plan}"));
    assert!(shown.starts_with(r#"{"trustedCAs":"1 CA certificate in PEM"}, from --trust-ca "#), "{shown}");
    assert!(
        plan.lines().any(|line| line.starts_with("  [helm]  ")
            && line.contains("/helm upgrade --install ")
            && line.contains(&format!(" -f {path} "))),
        "{plan}"
    );
    let plan = install(&dir, &["--no-k3s", "--trust-ca", "none"], None);
    assert!(plan.contains(r#"{"trustedCAs":""}, as --trust-ca none asks"#), "{plan}");
    // On Linux, without the flag, l8s can't tell the host's CAs from its distribution's, so it sets none.
    assert!(!install(&dir, &["--no-k3s"], None).contains("trustedCAs"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn join_passes_the_shell_s_proxy_to_k3s_reaching_the_server_directly() {
    if !joins_here() {
        return;
    }
    let dir = scratch("join-proxy");
    assert_k3s_proxied(
        &join(&dir, &[], Some(PROXY)),
        &format!("{PROXY_SHOWN},server.example.lan"),
    );
    assert!(!join(&dir, &[], None).contains("l8s-proxy"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_first_install_with_no_model_serves_the_default() {
    if !runs_here(
        "a host without a K3s server",
        !Path::new("/var/lib/rancher/k3s/server").exists(),
    ) {
        return;
    }
    let dir = scratch("install-default");
    let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes");
    let plan = dry_run(&dir, &["install", "--cpu", "--chart", chart.to_str().unwrap()], None);
    assert!(
        plan.contains(r#"--set-json 'models=["Qwen3-4B-Instruct-2507-GGUF"]'"#),
        "{plan}"
    );
    fs::remove_dir_all(&dir).unwrap();
}
