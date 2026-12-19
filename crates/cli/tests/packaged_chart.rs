//! A chart installed from its packaged archive, as the release notes say to verify and install it.

use std::fs;
use std::path::Path;
use std::process::Command;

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
        .env("APPDATA", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("LOCALAPPDATA", dir.join("cache"))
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
