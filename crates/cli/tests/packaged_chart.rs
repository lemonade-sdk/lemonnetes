//! A chart installed from its packaged archive, as the release notes say to verify and install it.

use std::fs;
use std::path::Path;
use std::process::Command;

use aws_lc_rs::digest::{SHA256, digest};

#[test]
fn install_keeps_a_packaged_chart_s_full_path_for_later_commands() {
    let dir = std::env::temp_dir().join(format!("l8s-test-packaged-{}", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("lemonnetes-0.1.0-alpha.tgz"), "").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args([
            "install",
            "--no-k3s",
            "--cpu",
            "--chart",
            "lemonnetes-0.1.0-alpha.tgz",
            "--dry-run",
        ])
        .current_dir(&dir)
        .env("USER", "alice")
        .env("USERNAME", "alice")
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("LOCALAPPDATA", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env_remove("L8S_CHART")
        .env_remove("L8S_CHART_VERSION")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let chart = stdout
        .split_once("upgrade --install --skip-crds lemonade ")
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("no chart upgrade in {stdout}"))
        .trim_matches('\'');
    assert!(
        Path::new(chart).is_absolute() && chart.ends_with("lemonnetes-0.1.0-alpha.tgz"),
        "{stdout}"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_released_chart_pulled_once_lists_its_catalog_offline() {
    let dir = std::env::temp_dir().join(format!("l8s-test-cached-chart-{}", std::process::id()));
    let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes");
    let chart_ref = "oci://registry.invalid/charts/lemonnetes";
    let named = hex::encode(digest(&SHA256, chart_ref.as_bytes()));
    let cached = dir.join(format!("cache/l8s/chart-{}-9.9.9/lemonnetes", &named[..16]));
    fs::create_dir_all(&cached).unwrap();
    for file in ["catalog.yaml", "values.yaml"] {
        fs::copy(chart.join(file), cached.join(file)).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args([
            "models",
            "catalog",
            "--chart",
            chart_ref,
            "--version",
            "9.9.9",
        ])
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("LOCALAPPDATA", dir.join("cache"))
        .output()
        .unwrap();
    fs::remove_dir_all(&dir).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("Qwen3-0.6B-GGUF"));
}
