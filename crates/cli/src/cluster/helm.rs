//! Helm, as l8s runs it: its commands, and a release Helm holds pending.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

use crate::config::Settings;
use crate::host::k3s::CURL_RETRY_FLAGS;
use crate::host::k3s::K3S_KUBECONFIG;
use crate::plan::{Run, checked_read};

/// The Helm l8s runs, which it fetches into its cache, whatever Helm is on `PATH`.
pub const HELM_VERSION: &str = "v4.3.3";
/// Each platform's archive of `HELM_VERSION` at get.helm.sh, by Rust's OS and architecture names,
/// with the SHA-256 Helm publishes beside it.
const HELM_ARCHIVES: [(&str, &str, &str, &str); 6] = [
    (
        "linux",
        "x86_64",
        "linux-amd64.tar.gz",
        "6cdf79e68da335e67f615c89c9ff090ff4733dbfef5ee8fd5f93ffbdd7460656",
    ),
    (
        "linux",
        "aarch64",
        "linux-arm64.tar.gz",
        "4df87b2eb63600185b960efb3eb16524e4cc50a0165555943639fae4ca462637",
    ),
    (
        "macos",
        "x86_64",
        "darwin-amd64.tar.gz",
        "5507653dc84c6df03802241446486777b421737ea15cf16f5bc59db8b31244fe",
    ),
    (
        "macos",
        "aarch64",
        "darwin-arm64.tar.gz",
        "f9159afca8952e25e7fd4f9b74b07cb402b11a6c38c5366f930cfd2ef27f5462",
    ),
    (
        "windows",
        "x86_64",
        "windows-amd64.zip",
        "ba71dfd72058f833fdbda342c8679afe934e5685b453c8adb5eea32ed56b8d18",
    ),
    (
        "windows",
        "aarch64",
        "windows-arm64.zip",
        "1ceedde39647d3ea2a06d1d2af3ef0e9133834400948339243c0032fb6b0a074",
    ),
];

/// Where l8s keeps `HELM_VERSION` in its `cache` directory.
pub fn helm_path(cache: &Path) -> PathBuf {
    cache
        .join(format!("helm-{HELM_VERSION}"))
        .join(if cfg!(windows) { "helm.exe" } else { "helm" })
}

/// Whether `path` is where l8s keeps its pinned Helm, rather than one `L8S_HELM` names.
pub fn pinned(path: &Path) -> bool {
    path.parent().and_then(Path::file_name) == Some(format!("helm-{HELM_VERSION}").as_ref())
}

/// Makes sure Helm is at `path`: there already, as `L8S_HELM`'s or one an operator put there for an
/// install with no internet, or fetched from get.helm.sh, checked against its pinned SHA-256, and
/// unpacked.
pub fn fetch_helm(path: &Path) -> Result<(), String> {
    // Each fetch's own files, since other l8s runs, or threads, may fetch at once.
    static FETCHES: AtomicUsize = AtomicUsize::new(0);
    // L8S_HELM's runs as it is, by its path or a name on PATH.
    if path.exists() || !pinned(path) {
        return Ok(());
    }
    let (archive, sha256) = HELM_ARCHIVES
        .iter()
        .find(|(os, arch, _, _)| *os == std::env::consts::OS && *arch == std::env::consts::ARCH)
        .map(|(_, _, archive, sha256)| (*archive, *sha256))
        .ok_or_else(|| {
            format!(
                "l8s has no Helm for {} on {}",
                std::env::consts::OS,
                std::env::consts::ARCH
            )
        })?;
    let dir = path.parent().ok_or("no directory for Helm")?;
    let fetch = format!("{}-{}", std::process::id(), FETCHES.fetch_add(1, Ordering::Relaxed));
    let downloaded = dir.join(format!("{archive}.{fetch}"));
    let url = format!("https://get.helm.sh/helm-{HELM_VERSION}-{archive}");
    let offline = format!(
        "; without the internet, put Helm {HELM_VERSION}'s {} at {}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        path.display()
    );
    Run::new(
        ["curl", "-fsSL"]
            .into_iter()
            .chain(CURL_RETRY_FLAGS)
            .chain(["--create-dirs", "-o"])
            .map(str::to_owned)
            .chain([downloaded.display().to_string(), url]),
    )
    .run(None)
    .map_err(|e| format!("{e}{offline}"))?;
    checked_read(&downloaded, sha256)?;
    let inside = format!(
        "{}/{}",
        archive.split('.').next().unwrap_or_default(),
        path.file_name().unwrap_or_default().to_string_lossy()
    );
    // Unpacked beside it, then moved into place whole, since a Helm at `path` counts as fetched.
    let unpacking = dir.join(format!(".unpacking-{fetch}"));
    let unpacked = fs::create_dir_all(&unpacking)
        .map_err(|e| format!("{}: {e}", unpacking.display()))
        .and_then(|()| {
            Run::new(["tar", "-xf"].into_iter().map(str::to_owned).chain([
                downloaded.display().to_string(),
                "-C".to_owned(),
                unpacking.display().to_string(),
                "--strip-components=1".to_owned(),
                inside,
            ]))
            .run(None)
        })
        .and_then(|()| {
            let name = path.file_name().unwrap_or_default();
            match fs::rename(unpacking.join(name), path) {
                // Windows refuses to replace a Helm another fetch put in place, or that runs.
                Err(_) if path.exists() => Ok(()),
                renamed => renamed.map_err(|e| format!("{}: {e}", path.display())),
            }
        });
    let _ = fs::remove_file(&downloaded);
    let _ = fs::remove_dir_all(&unpacking);
    unpacked
}

/// Whether the release exists where `settings` point, as Helm sees it: only Helm's own "release:
/// not found" is none, and any other error, such as an unreachable cluster, stays one.
pub fn installed(settings: &Settings) -> Result<bool, String> {
    match helm_output(settings, &["status", &settings.release]) {
        Ok(_) => Ok(true),
        Err(e) if e.contains("release: not found") => Ok(false),
        Err(e) => Err(e),
    }
}

/// Refuses a release Helm holds as `pending-install`, `pending-upgrade`, or `pending-rollback`,
/// from a run that stopped partway, saying how to free it; Helm itself only says "another
/// operation (install/upgrade/rollback) is in progress".
///
/// With `k3s_here`, a copy of the K3s server's own kubeconfig, it reads the release through that
/// copy, then deletes it, and the commands that free it reach K3s through its own
/// kubeconfig, as root.
pub fn check_release(settings: &Settings, k3s_here: Option<&Path>) -> Result<(), String> {
    let read = k3s_here.map_or_else(
        || settings.clone(),
        |copy| Settings {
            kubeconfig: Some(copy.to_owned()),
            context: None,
            ..settings.clone()
        },
    );
    let checked = (|| {
        let status = match helm_output(&read, &["status", &read.release, "-o", "json"]) {
            Ok(status) => status,
            Err(e) if e.contains("release: not found") => return Ok(()),
            Err(e) => return Err(e),
        };
        let status: Value = serde_json::from_str(&status).map_err(|e| format!("helm status: {e}"))?;
        let state = status
            .pointer("/info/status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !matches!(
            state,
            "pending-install" | "pending-upgrade" | "pending-rollback" | "uninstalling"
        ) {
            return Ok(());
        }
        let history: Vec<Value> = helm_output(&read, &["history", &read.release, "-o", "json"])
            .ok()
            .and_then(|history| serde_json::from_str(&history).ok())
            .unwrap_or_default();
        Err(match k3s_here {
            Some(_) => {
                let k3s = Settings {
                    kubeconfig: Some(PathBuf::from(K3S_KUBECONFIG)),
                    context: None,
                    ..settings.clone()
                };
                release_advice(state, &history, &k3s, true)
            }
            None => release_advice(state, &history, settings, false),
        })
    })();
    if let Some(copy) = k3s_here {
        let _ = fs::remove_file(copy);
    }
    checked
}

/// What to say of a release Helm holds as `state`, such as `pending-upgrade`, with `history`, its
/// revisions as `helm history -o json` lists them: how to free it, by the last revision Helm
/// deployed, since a bare `helm rollback` returns to the one before the current, which after a
/// stopped rollback can be the upgrade that failed. Each command reaches the cluster `settings`
/// does, through its kubeconfig and context, as l8s's own Helm does; with `root`, through sudo.
pub fn release_advice(state: &str, history: &[Value], settings: &Settings, root: bool) -> String {
    let (release, namespace) = (settings.release.as_str(), settings.namespace.as_str());
    let helm = |args: &[&str]| {
        let mut run = helm(settings, args.iter().copied(), namespace);
        run.root = root;
        run.to_string()
    };
    let deployed = history
        .iter()
        .rev()
        .find(|revision| revision["status"] == "deployed")
        .and_then(|revision| revision["revision"].as_i64());
    let free = match (state, deployed) {
        ("uninstalling", _) => format!(
            "finish the uninstall with {}, which keeps the models' volume",
            helm(&["uninstall", release])
        ),
        ("pending-upgrade" | "pending-rollback", Some(revision)) => format!(
            "return it to revision {revision}, the last Helm deployed, with {}, which starts Lemonade again if the upgrade stopped it",
            helm(&["rollback", release, &revision.to_string()])
        ),
        ("pending-upgrade" | "pending-rollback", None) => format!(
            "return it to the revision you mean, from {}, with {} <revision>",
            helm(&["history", release]),
            helm(&["rollback", release])
        ),
        _ => format!(
            "remove it with {}, which keeps the models' volume",
            helm(&["uninstall", release])
        ),
    };
    format!(
        "Helm holds release {release} in {namespace} as {state}: an install, upgrade, rollback, or uninstall stopped partway, as when it was killed, and Helm changes no release it holds so. Unless another l8s install or helm command is running on it now, {free}, then run l8s install again"
    )
}

/// Runs helm and returns what it printed.
pub fn helm_output(settings: &Settings, args: &[&str]) -> Result<String, String> {
    fetch_helm(&settings.helm)?;
    let run = helm(settings, args.iter().copied(), &settings.namespace);
    let (program, rest) = run.argv.split_first().ok_or("no helm")?;
    let output = Command::new(program)
        .args(rest)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if output.status.success() {
        String::from_utf8(output.stdout).map_err(|e| e.to_string())
    } else {
        Err(format!(
            "{run} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Helm with `args`, on the cluster `settings` names, in `namespace`.
pub fn helm(settings: &Settings, args: impl IntoIterator<Item = impl Into<String>>, namespace: &str) -> Run {
    let in_namespace = Settings {
        namespace: namespace.to_owned(),
        ..settings.clone()
    };
    Run::new(
        std::iter::once(settings.helm.display().to_string())
            .chain(args.into_iter().map(Into::into))
            .chain(in_namespace.helm_flags()),
    )
}

/// Whether `chart` is a chart directory, as in a clone of the repository.
pub fn is_local(chart: &str) -> bool {
    Path::new(chart).join("Chart.yaml").is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Flags;

    fn cache(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("l8s-helm-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_pinned_helm_is_fetched_checked_and_runs() {
        let dir = cache("fetched");
        let path = helm_path(&dir);
        fetch_helm(&path).unwrap();
        let shown = Command::new(&path).args(["version", "--short"]).output().unwrap();
        let left: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        fs::remove_dir_all(&dir).unwrap();
        assert!(String::from_utf8_lossy(&shown.stdout).starts_with(HELM_VERSION));
        assert_eq!(left, [path.file_name().unwrap()]);
    }

    #[test]
    fn helm_fetched_at_once_by_several_runs_runs_for_each() {
        let dir = cache("at-once");
        let path = helm_path(&dir);
        let fetched: Vec<Result<(), String>> = std::thread::scope(|scope| {
            let fetches: Vec<_> = (0..4).map(|_| scope.spawn(|| fetch_helm(&path))).collect();
            fetches.into_iter().map(|f| f.join().unwrap()).collect()
        });
        let shown = Command::new(&path).args(["version", "--short"]).output();
        fs::remove_dir_all(&dir).unwrap();
        assert!(fetched.iter().all(Result::is_ok), "{fetched:?}");
        assert!(String::from_utf8_lossy(&shown.unwrap().stdout).starts_with(HELM_VERSION));
    }

    // A placed Helm runs as it is, with no download, as for an install with no internet.
    #[cfg(unix)]
    #[test]
    fn a_helm_put_in_place_runs_with_no_download() {
        let dir = cache("placed");
        let settings = crate::test_support::settings(Flags::default(), dir.join("config"), dir.clone());
        fs::create_dir_all(settings.helm.parent().unwrap()).unwrap();
        let said = {
            let _fork = crate::test_support::FORK.lock().unwrap();
            // A child writes it: a fork by a test that doesn't take FORK would otherwise inherit
            // this process's write descriptor, and the exec below could fail with ETXTBSY.
            let script = "printf '#!/bin/sh\\necho placed \"$1\"\\n' > \"$0\" && chmod 755 \"$0\"";
            let written = Command::new("sh").args(["-c", script]).arg(&settings.helm).status();
            assert!(written.unwrap().success());
            helm_output(&settings, &["version"])
        };
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(said.unwrap(), "placed version\n");
    }
}
