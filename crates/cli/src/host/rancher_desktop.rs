//! Rancher Desktop's Kubernetes on Windows and macOS: its settings, checked before l8s starts it.
//! Its VM's memory stays as you set it, since changing it restarts what runs there; the plan's fit
//! check refuses a Node with too little.

use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;

use crate::cmd::install::Os;
use crate::config::Settings;
use crate::plan::{Run, Step};

/// The Kubernetes Rancher Desktop runs, as CI tests it.
pub const RANCHER_DESKTOP_KUBERNETES: &str = "1.37.1";
pub const RANCHER_DESKTOP_ENGINE: &str = "containerd";
pub const RANCHER_DESKTOP_CONTEXT: &str = "rancher-desktop";
/// The Node Rancher Desktop runs in its Lima VM, as on macOS.
pub const RANCHER_DESKTOP_LIMA_NODE: &str = "lima-rancher-desktop";
/// How long Rancher Desktop may take to start, as CI allows it; its start can hang on Windows.
pub const RANCHER_DESKTOP_START: Duration = Duration::from_mins(6);
/// Rancher Desktop's settings on `os`: `rdctl list-settings`'s while it runs, else those it keeps in
/// `settings_json`, else none, before it first starts. Refused without `rdctl` on PATH, as in a
/// terminal opened before Rancher Desktop was installed.
pub fn rancher_desktop_settings(rdctl: &str, os: Os) -> Result<Option<Value>, String> {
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
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(rdctl_missing(rdctl, os)),
        _ => {}
    }
    let Some(path) = settings_json(os, std::env::var_os) else {
        return Ok(None);
    };
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// The settings.json Rancher Desktop keeps on `os`, from the environment's `var`: in
/// `%LOCALAPPDATA%` on Windows, and in `~/Library/Preferences` on macOS.
fn settings_json(os: Os, var: impl Fn(&'static str) -> Option<OsString>) -> Option<PathBuf> {
    let (base, file) = match os {
        Os::Windows => ("LOCALAPPDATA", "rancher-desktop/settings.json"),
        Os::MacOs => ("HOME", "Library/Preferences/rancher-desktop/settings.json"),
        Os::Linux | Os::Other => return None,
    };
    var(base).map(|dir| Path::new(&dir).join(file))
}

/// How to put `rdctl` on PATH on `os`.
fn rdctl_missing(rdctl: &str, os: Os) -> String {
    if os == Os::MacOs {
        format!(
            "{rdctl} isn't on PATH: install Rancher Desktop, as brew install --cask rancher does, and open it once, which puts rdctl in ~/.rd/bin; then open a new terminal, since one opened before doesn't find it"
        )
    } else {
        format!(
            "{rdctl} isn't on PATH: install Rancher Desktop, then open a new PowerShell, since one opened before the install doesn't find it"
        )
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
/// l8s's cache, since rdctl hands its output handles on to Rancher Desktop, which keeps them; past
/// the deadline, how to unstick it on `os`.
pub fn rancher_desktop_steps(settings: &Settings, os: Os) -> [Step; 2] {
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
    let stuck = if os == Os::MacOs {
        "Rancher Desktop may be stuck starting: quit it, or run rdctl shutdown, and run l8s install again"
    } else {
        "Rancher Desktop may be stuck starting: quit it, run wsl --shutdown, and run l8s install again"
    };
    start.deadline = Some((RANCHER_DESKTOP_START, stuck));
    start.log = Some(settings.dirs.cache.join("rdctl-start.log"));
    [Step::RancherDesktop, Step::Run(start)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_settings_json_is_in_localappdata_on_windows_and_library_preferences_on_a_mac() {
        let var = |name: &str| match name {
            "LOCALAPPDATA" => Some(OsString::from(r"C:\Users\alice\AppData\Local")),
            "HOME" => Some(OsString::from("/Users/alice")),
            _ => None,
        };
        assert_eq!(
            settings_json(Os::Windows, var),
            Some(Path::new(r"C:\Users\alice\AppData\Local").join("rancher-desktop/settings.json"))
        );
        assert_eq!(
            settings_json(Os::MacOs, var),
            Some(Path::new("/Users/alice").join("Library/Preferences/rancher-desktop/settings.json"))
        );
        assert_eq!(settings_json(Os::Linux, var), None);
        assert_eq!(settings_json(Os::MacOs, |_| None), None);
    }

    #[test]
    fn without_rdctl_on_path_it_says_to_open_a_new_terminal_or_powershell() {
        let missing = |os| rancher_desktop_settings("l8s-test-no-such-rdctl", os).unwrap_err();
        let windows = missing(Os::Windows);
        assert!(windows.contains("open a new PowerShell"), "{windows}");
        let mac = missing(Os::MacOs);
        assert!(
            mac.contains("brew install --cask rancher")
                && mac.contains("~/.rd/bin")
                && mac.contains("open a new terminal"),
            "{mac}"
        );
    }

    #[test]
    fn a_stuck_start_says_wsl_on_windows_and_rdctl_shutdown_on_a_mac() {
        let settings = crate::test_support::alice(crate::config::Flags::default());
        let hint = |os| match &rancher_desktop_steps(&settings, os)[1] {
            Step::Run(run) => run.deadline.map_or("", |(_, hint)| hint),
            _ => "",
        };
        assert!(hint(Os::Windows).contains("wsl --shutdown"), "{}", hint(Os::Windows));
        assert!(hint(Os::MacOs).contains("rdctl shutdown"), "{}", hint(Os::MacOs));
    }
}
