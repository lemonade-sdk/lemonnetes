//! Rancher Desktop's Kubernetes on Windows and macOS: its settings, checked before l8s starts it.
//! On a Mac, its first start gets a VM sized from the Mac's memory; after that, the VM's memory
//! stays as you set it, since changing it restarts what runs there, and the plan's fit check
//! refuses a Node with too little.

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
/// Where Rancher Desktop's app keeps rdctl on a Mac, in /Applications or ~/Applications, before
/// its first start puts it in ~/.rd/bin.
const MAC_APP_RDCTL: &str = "Applications/Rancher Desktop.app/Contents/Resources/resources/darwin/bin/rdctl";

/// Rancher Desktop as `l8s install` finds it on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RancherDesktopHere {
    /// The rdctl l8s runs: `rdctl` on PATH, else, on a Mac, the one in ~/.rd/bin or in Rancher
    /// Desktop's app, so a terminal opened before Rancher Desktop was installed or first started
    /// needs no other; else `rdctl`, which the plan's check refuses, saying how to install it.
    pub rdctl: String,
    /// On a Mac, before Rancher Desktop's first start, with no settings and not running: the memory
    /// its VM gets, in GB, from `vm_memory_gb`. None once it has settings, which l8s leaves as they
    /// are.
    pub first_start_memory_gb: Option<u32>,
}

impl Default for RancherDesktopHere {
    fn default() -> Self {
        Self {
            rdctl: "rdctl".to_owned(),
            first_start_memory_gb: None,
        }
    }
}

impl RancherDesktopHere {
    /// Rancher Desktop on this host, which runs `os`.
    pub fn this(os: Os) -> Self {
        let home = std::env::home_dir();
        let is_file = |path: &Path| path.is_file();
        let rdctl = find_rdctl(os, std::env::var_os("PATH"), home.as_deref(), &is_file);
        let first_start = os == Os::MacOs && matches!(rancher_desktop_settings(&rdctl, os), Ok(None));
        Self {
            first_start_memory_gb: first_start
                .then(host_memory_gib)
                .flatten()
                .map(vm_memory_gb)
                .filter(|&gb| gb > 0),
            rdctl,
        }
    }
}

/// The rdctl to run on `os`, from `path`, PATH's value, and `home`, where `found` says which files
/// exist: `rdctl` itself when it's on PATH; on a Mac, the first of ~/.rd/bin's, /Applications's,
/// and ~/Applications's; else `rdctl`.
fn find_rdctl(os: Os, path: Option<OsString>, home: Option<&Path>, found: &dyn Fn(&Path) -> bool) -> String {
    let name = if os == Os::Windows { "rdctl.exe" } else { "rdctl" };
    let dirs: Vec<PathBuf> = path
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if dirs.iter().any(|dir| found(dir.join(name).as_path())) {
        return "rdctl".to_owned();
    }
    if os != Os::MacOs {
        return "rdctl".to_owned();
    }
    let mut candidates = Vec::new();
    if let Some(home) = home {
        candidates.push(home.join(".rd/bin/rdctl"));
    }
    candidates.push(Path::new("/").join(MAC_APP_RDCTL));
    if let Some(home) = home {
        candidates.push(home.join(MAC_APP_RDCTL));
    }
    candidates
        .into_iter()
        .find(|candidate| found(candidate.as_path()))
        .map_or_else(|| "rdctl".to_owned(), |rdctl| rdctl.display().to_string())
}

/// This Mac's memory in whole GiB, as `sysctl hw.memsize` gives it in bytes.
fn host_memory_gib() -> Option<u32> {
    let output = Command::new("/usr/sbin/sysctl")
        .args(["-n", "hw.memsize"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let bytes: u64 = String::from_utf8_lossy(&output.stdout).trim().parse().ok()?;
    u32::try_from(bytes >> 30).ok()
}

/// The memory, in GB, a first start gives Rancher Desktop's VM on a Mac of `host_gib`: 10 GB, which
/// holds the default model's 6.4 GiB pod beside Kubernetes, up to a 23 GB Mac, then half the
/// Mac's; never more than leaves the Mac 4 GB.
pub fn vm_memory_gb(host_gib: u32) -> u32 {
    let wanted = if host_gib >= 24 { host_gib / 2 } else { 10 };
    wanted.min(host_gib.saturating_sub(4))
}

/// The memory, in GB, l8s would give Rancher Desktop's VM on this host, for the fix that says how
/// much to give it: `vm_memory_gb` of this Mac's memory, else 10 GB.
pub fn suggested_vm_memory_gb() -> u32 {
    if Os::this() == Os::MacOs {
        host_memory_gib().map_or(10, vm_memory_gb)
    } else {
        10
    }
}

/// Rancher Desktop's settings on `os`: `rdctl list-settings`'s while it runs, else those it keeps in
/// `settings_json`, else none, before it first starts. Refused without `rdctl`, as on PATH or, on a
/// Mac, in Rancher Desktop's app.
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

/// How to install Rancher Desktop, or put `rdctl` on PATH, on `os`.
fn rdctl_missing(rdctl: &str, os: Os) -> String {
    if os == Os::MacOs {
        "Rancher Desktop isn't installed: it isn't in /Applications or ~/Applications, and rdctl isn't on PATH. Install it with brew install --cask rancher, and run l8s install again, which starts it".to_owned()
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

/// Rancher Desktop's settings checked, then its Kubernetes started by `here`'s rdctl, with rdctl's
/// output in a log in l8s's cache, since rdctl hands its output handles on to Rancher Desktop, which
/// keeps them; past the deadline, how to unstick it on `os`. A Mac's first start also sizes the
/// VM, and starts Rancher Desktop at login, in the background, as an app that serves does.
pub fn rancher_desktop_steps(settings: &Settings, os: Os, here: &RancherDesktopHere) -> [Step; 2] {
    let mut argv = vec![
        here.rdctl.clone(),
        "start".to_owned(),
        "--no-modal-dialogs".to_owned(),
        "--kubernetes.enabled".to_owned(),
        format!("--kubernetes.version={RANCHER_DESKTOP_KUBERNETES}"),
        format!("--container-engine.name={RANCHER_DESKTOP_ENGINE}"),
    ];
    if let Some(gb) = here.first_start_memory_gb.filter(|_| os == Os::MacOs) {
        argv.extend([
            format!("--virtual-machine.memory-in-gb={gb}"),
            "--application.auto-start".to_owned(),
            "--application.start-in-background".to_owned(),
        ]);
    }
    argv.extend([
        "--wait".to_owned(),
        format!(
            "--wait-timeout={}s",
            RANCHER_DESKTOP_START.saturating_sub(Duration::from_secs(30)).as_secs()
        ),
    ]);
    let mut start = Run::new(argv);
    let stuck = if os == Os::MacOs {
        "Rancher Desktop may be stuck starting: quit it, or run rdctl shutdown, and run l8s install again"
    } else {
        "Rancher Desktop may be stuck starting: quit it, run wsl --shutdown, and run l8s install again"
    };
    start.deadline = Some((RANCHER_DESKTOP_START, stuck));
    start.log = Some(settings.dirs.cache.join("rdctl-start.log"));
    [Step::RancherDesktop(here.rdctl.clone()), Step::Run(start)]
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
    fn without_rdctl_it_says_to_open_a_new_powershell_or_install_with_brew() {
        let missing = |os| rancher_desktop_settings("l8s-test-no-such-rdctl", os).unwrap_err();
        let windows = missing(Os::Windows);
        assert!(windows.contains("open a new PowerShell"), "{windows}");
        let mac = missing(Os::MacOs);
        assert!(
            mac.contains("Install it with brew install --cask rancher, and run l8s install again"),
            "{mac}"
        );
        assert!(!mac.contains("new terminal"), "{mac}");
    }

    // A Mac's paths take Unix's separators, which Windows would join with its own.
    #[cfg(unix)]
    #[test]
    fn rdctl_on_path_comes_first_then_on_a_mac_rd_bin_then_the_app() {
        let home = Path::new("/Users/alice");
        let app = "/Applications/Rancher Desktop.app/Contents/Resources/resources/darwin/bin/rdctl";
        let user_app = "/Users/alice/Applications/Rancher Desktop.app/Contents/Resources/resources/darwin/bin/rdctl";
        let find = |os, path: Option<&str>, here: &[&str]| {
            let found = |p: &Path| here.iter().any(|h| Path::new(h) == p);
            find_rdctl(os, path.map(OsString::from), Some(home), &found)
        };
        assert_eq!(
            find(Os::MacOs, Some("/opt/homebrew/bin"), &["/opt/homebrew/bin/rdctl", app]),
            "rdctl"
        );
        assert_eq!(
            find(Os::MacOs, Some("/usr/bin"), &["/Users/alice/.rd/bin/rdctl", app]),
            "/Users/alice/.rd/bin/rdctl"
        );
        assert_eq!(find(Os::MacOs, None, &[app, user_app]), app);
        assert_eq!(find(Os::MacOs, Some("/usr/bin"), &[user_app]), user_app);
        // Nowhere: the check's refusal says how to install it.
        assert_eq!(find(Os::MacOs, Some("/usr/bin"), &[]), "rdctl");
        // Windows looks only on PATH, where a new PowerShell finds it.
        assert_eq!(find(Os::Windows, None, &[app]), "rdctl");
    }

    #[test]
    fn a_mac_s_first_start_gives_the_vm_10_gb_or_half_a_larger_mac_s_and_leaves_4_gb() {
        assert_eq!(vm_memory_gb(8), 4);
        assert_eq!(vm_memory_gb(16), 10);
        assert_eq!(vm_memory_gb(18), 10);
        assert_eq!(vm_memory_gb(24), 12);
        assert_eq!(vm_memory_gb(36), 18);
        assert_eq!(vm_memory_gb(64), 32);
        assert_eq!(vm_memory_gb(4), 0);
    }

    #[test]
    fn only_a_mac_s_first_start_sizes_the_vm_and_starts_at_login_in_the_background() {
        let settings = crate::test_support::alice(crate::config::Flags::default());
        let argv = |os, here: &RancherDesktopHere| match &rancher_desktop_steps(&settings, os, here)[1] {
            Step::Run(run) => run.argv.clone(),
            _ => Vec::new(),
        };
        let first = RancherDesktopHere {
            rdctl: "/Users/alice/.rd/bin/rdctl".to_owned(),
            first_start_memory_gb: Some(12),
        };
        let mac = argv(Os::MacOs, &first);
        assert_eq!(mac.first().map(String::as_str), Some("/Users/alice/.rd/bin/rdctl"));
        for flag in [
            "--virtual-machine.memory-in-gb=12",
            "--application.auto-start",
            "--application.start-in-background",
        ] {
            assert!(mac.iter().any(|a| a == flag), "{mac:?}");
        }
        assert_eq!(mac.last().map(String::as_str), Some("--wait-timeout=330s"));
        let again = argv(Os::MacOs, &RancherDesktopHere::default());
        let sized = |argv: &[String]| argv.iter().any(|a| a.starts_with("--virtual-machine"));
        let at_login = |argv: &[String]| argv.iter().any(|a| a.starts_with("--application"));
        assert!(!sized(&again) && !at_login(&again), "{again:?}");
        let windows = argv(Os::Windows, &first);
        assert!(!sized(&windows) && !at_login(&windows), "{windows:?}");
    }

    #[test]
    fn a_stuck_start_says_wsl_on_windows_and_rdctl_shutdown_on_a_mac() {
        let settings = crate::test_support::alice(crate::config::Flags::default());
        let hint = |os| match &rancher_desktop_steps(&settings, os, &RancherDesktopHere::default())[1] {
            Step::Run(run) => run.deadline.map_or("", |(_, hint)| hint),
            _ => "",
        };
        assert!(hint(Os::Windows).contains("wsl --shutdown"), "{}", hint(Os::Windows));
        assert!(hint(Os::MacOs).contains("rdctl shutdown"), "{}", hint(Os::MacOs));
    }
}
