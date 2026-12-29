//! `l8s env` with a key, saved by `l8s key create` or in `L8S_KEY`, in each shell's syntax.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use aws_lc_rs::digest::{SHA256, digest};

fn l8s(config: &Path, args: &[&str], key: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_l8s"));
    command
        .arg("env")
        .args(args)
        .args([
            "--gateway-url",
            "https://192.0.2.10:13308/v1",
            "--ca",
            "ca.pem",
            "--kubeconfig",
        ])
        .arg(config.join("kubeconfig"))
        .env("XDG_CONFIG_HOME", config)
        .env("XDG_CACHE_HOME", config)
        .env("LOCALAPPDATA", config)
        .env_remove("L8S_NAMESPACE")
        .env_remove("L8S_CONTEXT");
    match key {
        Some(key) => command.env("L8S_KEY", key),
        None => command.env_remove("L8S_KEY"),
    };
    command.output().unwrap()
}

fn stdout(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn env_sets_the_models_and_the_tools_urls_in_both_shells() {
    let dir = std::env::temp_dir().join(format!("l8s-test-env-{}", std::process::id()));
    let sh = stdout(l8s(&dir, &["--shell", "sh"], Some("l8s-example")));
    let powershell = stdout(l8s(&dir, &["--shell", "powershell"], Some("l8s-example")));
    assert_eq!(
        sh,
        "export OPENAI_BASE_URL='https://192.0.2.10:13308/v1'\n\
         export L8S_MCP_URL='https://192.0.2.10:13308/mcp'\n\
         export OPENAI_API_KEY='l8s-example'\n\
         export L8S_CA='ca.pem'\n\
         export NODE_EXTRA_CA_CERTS='ca.pem'\n"
    );
    assert!(
        powershell
            .lines()
            .any(|line| line == "$env:L8S_MCP_URL = 'https://192.0.2.10:13308/mcp'"),
        "{powershell}"
    );
}

#[test]
fn env_takes_the_named_person_s_saved_key_else_l8s_key_else_the_only_one_saved() {
    let dir = std::env::temp_dir().join(format!("l8s-test-env-saved-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    // l8s's directory for the cluster it reaches, by its kubeconfig, whose context and server it can't read.
    let named = format!("{}\n\n", dir.join("kubeconfig").display());
    let cluster = hex::encode(digest(&SHA256, named.as_bytes()));
    let saved = dir
        .join("l8s/clusters")
        .join(&cluster[..16])
        .join("keys/lemonade");
    fs::create_dir_all(&saved).unwrap();
    fs::write(saved.join("alice"), "l8s-alice\n").unwrap();
    let key = |args: &[&str], env: Option<&str>| {
        stdout(l8s(&dir, &[&["--shell", "sh"], args].concat(), env))
            .lines()
            .find_map(|line| line.strip_prefix("export OPENAI_API_KEY="))
            .map(str::to_owned)
    };
    assert_eq!(key(&[], None).as_deref(), Some("'l8s-alice'"));
    assert_eq!(key(&[], Some("l8s-own")).as_deref(), Some("'l8s-own'"));
    fs::write(saved.join("bob"), "l8s-bob\n").unwrap();
    assert_eq!(
        key(&["--user", "bob"], Some("l8s-own")).as_deref(),
        Some("'l8s-bob'")
    );
    let several = l8s(&dir, &["--shell", "sh"], None);
    assert!(!several.status.success());
    assert_eq!(
        String::from_utf8_lossy(&several.stderr),
        "l8s: keys are saved for several people, so pick one with --user: alice, bob\n"
    );
    let unsaved = l8s(&dir, &["--shell", "sh", "--user", "carol"], None);
    assert_eq!(
        String::from_utf8_lossy(&unsaved.stderr),
        "l8s: no key saved for carol in lemonade: l8s key create --user carol saves one\n"
    );
    fs::remove_dir_all(&dir).unwrap();
}
