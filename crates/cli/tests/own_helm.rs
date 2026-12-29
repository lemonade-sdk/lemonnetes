//! `L8S_HELM` names the Helm l8s runs, as it is, in place of the pinned one it fetches.

use std::fs;
use std::process::Command;

#[test]
fn l8s_runs_the_helm_l8s_helm_names_by_its_path_or_on_path_and_fetches_none() {
    let name = if cfg!(windows) { "helm.exe" } else { "helm" };
    let path = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
        .expect("this test needs a Helm on PATH, which CI's Rust jobs install");
    for helm in [path.display().to_string(), "helm".to_owned()] {
        let dir = std::env::temp_dir().join(format!("l8s-test-own-helm-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let chart = "oci://127.0.0.1:1/charts/lemonnetes";
        let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
            .args(["models", "catalog", "--chart", chart])
            .env("L8S_HELM", &helm)
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_CACHE_HOME", dir.join("cache"))
            .env("LOCALAPPDATA", dir.join("cache"))
            .output()
            .unwrap();
        let fetched = fs::read_dir(dir.join("cache/l8s"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with("helm-"));
        fs::remove_dir_all(&dir).unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        // Helm's own refusal of the unreachable registry shows that Helm ran. The command quotes a
        // Windows path, for its backslashes.
        let ran = stderr.lines().next().unwrap_or_default();
        assert!(
            ran.starts_with("l8s: ")
                && ran.contains(&helm)
                && ran.contains(&format!(" pull {chart} "))
                && stderr.contains("Error: "),
            "{helm}: {stderr}"
        );
        assert!(
            !fetched,
            "l8s fetched its pinned Helm though L8S_HELM names {helm}"
        );
    }
}
