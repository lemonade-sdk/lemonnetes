//! Rancher Desktop's Kubernetes on Windows: its settings, checked before l8s starts it.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;

use crate::config::Settings;
use crate::plan::{Run, Step};

/// The Kubernetes Rancher Desktop runs, as CI tests it.
pub const RANCHER_DESKTOP_KUBERNETES: &str = "1.37.1";
pub const RANCHER_DESKTOP_ENGINE: &str = "containerd";
pub const RANCHER_DESKTOP_CONTEXT: &str = "rancher-desktop";
/// How long Rancher Desktop may take to start, as CI allows it; its start can hang on Windows.
pub const RANCHER_DESKTOP_START: Duration = Duration::from_mins(6);
/// Rancher Desktop's settings: `rdctl list-settings`'s while it runs, else those it keeps in
/// `%LOCALAPPDATA%`, else none, before it first starts. Refused without `rdctl` on PATH, as in a
/// PowerShell opened before Rancher Desktop was installed.
pub fn rancher_desktop_settings(rdctl: &str) -> Result<Option<Value>, String> {
    let listed = Command::new(rdctl)
        .arg("list-settings")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match listed {
        Ok(output) if output.status.success() => {
            return serde_json::from_slice(&output.stdout)
                .map(Some)
                .map_err(|e| format!("rdctl list-settings: {e}"));
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(format!(
                "{rdctl} isn't on PATH: install Rancher Desktop, then open a new PowerShell, since one opened before the install doesn't find it"
            ));
        }
        _ => {}
    }
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return Ok(None);
    };
    let path = Path::new(&local).join("rancher-desktop/settings.json");
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Refuses to start Rancher Desktop at settings that change its Kubernetes, which can remove its
/// workloads, or its container engine.
pub fn check_rancher_desktop(settings: Option<&Value>) -> Result<(), String> {
    let Some(settings) = settings else {
        return Ok(());
    };
    // Rancher Desktop's own defaults fill a settings.json that lacks them.
    let engine = settings
        .pointer("/containerEngine/name")
        .and_then(Value::as_str)
        .unwrap_or("moby");
    let on = settings
        .pointer("/kubernetes/enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let version = settings
        .pointer("/kubernetes/version")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut changes = Vec::new();
    if engine != RANCHER_DESKTOP_ENGINE {
        changes.push(format!(
            "its container engine from {engine} to {RANCHER_DESKTOP_ENGINE}"
        ));
    }
    if on && !version.is_empty() && version != RANCHER_DESKTOP_KUBERNETES {
        changes.push(format!(
            "its Kubernetes from {version} to {RANCHER_DESKTOP_KUBERNETES}, which can remove what runs there"
        ));
    }
    if changes.is_empty() {
        return Ok(());
    }
    Err(format!(
        "l8s install would change Rancher Desktop's settings: {}. To let it, run rdctl start --kubernetes.version={RANCHER_DESKTOP_KUBERNETES} --container-engine.name={RANCHER_DESKTOP_ENGINE}, which applies them whether Rancher Desktop runs or not, or set them in its Preferences, and run l8s install again; to install on Rancher Desktop's Kubernetes as it is, run l8s install --no-k3s --cpu",
        changes.join(", and ")
    ))
}

/// Rancher Desktop's settings checked, then its Kubernetes started, with rdctl's output in a log in
/// l8s's cache, since rdctl hands its output handles on to Rancher Desktop, which keeps them.
pub fn rancher_desktop_steps(settings: &Settings) -> [Step; 3] {
    let mut start = Run::new([
        "rdctl".to_owned(),
        "start".to_owned(),
        "--no-modal-dialogs".to_owned(),
        "--kubernetes.enabled".to_owned(),
        format!("--kubernetes.version={RANCHER_DESKTOP_KUBERNETES}"),
        format!("--container-engine.name={RANCHER_DESKTOP_ENGINE}"),
        "--wait".to_owned(),
        format!(
            "--wait-timeout={}s",
            RANCHER_DESKTOP_START.saturating_sub(Duration::from_secs(30)).as_secs()
        ),
    ]);
    start.deadline = Some((
        RANCHER_DESKTOP_START,
        "Rancher Desktop may be stuck starting: quit it, run wsl --shutdown, and run l8s install again",
    ));
    start.log = Some(settings.dirs.cache.join("rdctl-start.log"));
    [
        Step::Stage(crate::console::Stage::new(
            "Starting Rancher Desktop",
            "Started Rancher Desktop",
        )),
        Step::RancherDesktop,
        Step::Run(start),
    ]
}
