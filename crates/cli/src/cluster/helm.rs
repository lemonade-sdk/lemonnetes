//! Helm, as l8s runs it: its commands, a release Helm holds pending, and a failed upgrade's
//! rollback.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use k8s_openapi::api::core::v1::Secret;
use kube::Api;
use kube::api::ListParams;
use serde_json::Value;

use crate::cmd::install::HELM_MINIMUM;
use crate::cmd::status;
use crate::config::Settings;
use crate::host::k3s::K3S_KUBECONFIG;
use crate::plan::Run;

/// Refuses a plan whose Helm doesn't run, or is older than [`HELM_MINIMUM`], before any step
/// changes the host: K3s and Rancher Desktop bring none of their own.
pub fn check_helm(helm: &Path) -> Result<(), String> {
    match Command::new(helm).args(["version", "--short"]).output() {
        Ok(output) if output.status.success() => {
            check_helm_version(String::from_utf8_lossy(&output.stdout).trim())
        }
        Ok(output) => Err(format!(
            "{} version --short failed: {}",
            helm.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Err(e) => Err(format!(
            "l8s runs Helm, and {} doesn't start ({e}): install Helm, as https://helm.sh/docs/intro/install/ says, or name it with --helm or L8S_HELM",
            helm.display()
        )),
    }
}

/// Refuses `short`, what `helm version --short` printed, below [`HELM_MINIMUM`] or not a version,
/// as Helm 2's `Client: v2.17.0+ga690bad` isn't.
pub fn check_helm_version(short: &str) -> Result<(), String> {
    match helm_version(short) {
        Some(version) if version >= HELM_MINIMUM => Ok(()),
        _ => {
            let (major, minor, patch) = HELM_MINIMUM;
            Err(format!(
                "l8s needs Helm {major}.{minor}.{patch} or later; you have {short}: install a newer one, as https://helm.sh/docs/intro/install/ says, or name it with --helm or L8S_HELM"
            ))
        }
    }
}

/// The major, minor, and patch of a Helm version, such as `v3.22.1+g1234abc` or `v4.0.0`.
pub fn helm_version(short: &str) -> Option<(u64, u64, u64)> {
    let core = short.strip_prefix('v')?.split(['+', '-']).next()?;
    let mut parts = core.split('.').map(|part| part.parse().ok());
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Some(major)), Some(Some(minor)), Some(Some(patch)), None) => {
            Some((major, minor, patch))
        }
        _ => None,
    }
}

/// The label l8s puts on its `helm upgrade` of a release, with a value of its own for each upgrade.
pub const ATTEMPT: &str = "l8s-attempt";
/// The release's revisions, oldest first, as `helm history` lists them, or none if it can't.
pub fn revisions(settings: &Settings) -> Vec<Value> {
    helm_output(settings, &["history", &settings.release, "-o", "json"])
        .ok()
        .and_then(|history| serde_json::from_str(&history).ok())
        .unwrap_or_default()
}

/// What `recover` does after a failed upgrade, from the revision the upgrade made, if any, and
/// Helm's history of the release, oldest first.
#[derive(Debug, PartialEq, Eq)]
pub enum Recovery {
    /// Helm made no revision, as when it refused the upgrade.
    NoRevision,
    /// No revision ever deployed.
    NoneDeployed,
    /// Roll back to the last revision that deployed.
    RollBack { to: i64 },
}

/// What to do after an upgrade whose revision is `made`, with the release's `history` as `helm
/// history` lists it.
pub fn recovery(made: Option<i64>, history: &[Value]) -> Recovery {
    if made.is_none() {
        return Recovery::NoRevision;
    }
    history
        .iter()
        .rev()
        .find(|r| r["status"] == "deployed")
        .and_then(|r| r["revision"].as_i64())
        .map_or(Recovery::NoneDeployed, |to| Recovery::RollBack { to })
}

/// After an upgrade, labeled with `attempt`, failed with `failed`: why its revision's download Job
/// failed, if it did, then a rollback to the last revision Helm deployed, which downloads that
/// revision's models and starts Lemonade on them, if Helm made a revision and marked it failed.
pub async fn recover(settings: &Settings, failed: String, attempt: &str) -> String {
    let mut message = failed;
    let client = settings.client(false).await.ok();
    let release = &settings.release;
    // Helm labels the Secret that records a revision with its upgrade's labels, and keeps them on
    // a later revision made from that one, so the lowest with this attempt's label is the one it
    // made.
    let mut made = None;
    if let Some(client) = &client
        && let Ok(secrets) = Api::<Secret>::namespaced(client.clone(), &settings.namespace)
            .list(
                &ListParams::default()
                    .labels(&format!("owner=helm,name={release},{ATTEMPT}={attempt}")),
            )
            .await
    {
        made = secrets
            .items
            .iter()
            .filter_map(|s| {
                s.metadata
                    .labels
                    .as_ref()?
                    .get("version")?
                    .parse::<i64>()
                    .ok()
            })
            .min();
    }
    if let (Some(client), Some(made)) = (client, made)
        && let Some(lines) = status::download_failure(client, settings, made).await
    {
        message.push_str("\nThe download Job failed:\n");
        message.push_str(&lines);
    }
    let revision = match recovery(made, &revisions(settings)) {
        Recovery::NoRevision => {
            message.push_str(
                "\nHelm made no new revision for this upgrade, so l8s rolls nothing back: fix what Helm says above, and run l8s again.",
            );
            return message;
        }
        Recovery::NoneDeployed => {
            message.push_str("\nHelm has no deployed revision to roll back to: fix the values, and run l8s install again.");
            return message;
        }
        Recovery::RollBack { to } => to,
    };
    eprintln!("l8s: rolling {release} back to revision {revision}, the last that deployed");
    let rolled = match helm_output(
        settings,
        &[
            "rollback",
            release,
            &revision.to_string(),
            "--timeout",
            "30m",
        ],
    ) {
        Ok(_) => format!(
            "l8s rolled {release} back to revision {revision}, and Lemonade serves its models again once l8s status says so. Fix the values, and run l8s install again."
        ),
        Err(e) => format!(
            "Rolling back to revision {revision} failed too, so Lemonade may stay stopped: {e}\nRoll back by hand once that's fixed: {}",
            helm(
                settings,
                ["rollback".to_owned(), release.clone(), revision.to_string()],
                &settings.namespace
            )
        ),
    };
    message.push('\n');
    message.push_str(&rolled);
    message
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
        let status: Value =
            serde_json::from_str(&status).map_err(|e| format!("helm status: {e}"))?;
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
    let run = helm(settings, args.iter().copied(), &settings.namespace);
    let (program, rest) = run.argv.split_first().ok_or("no helm")?;
    let output = Command::new(program)
        .args(rest)
        .output()
        .map_err(|e| format!("{program}: {e}; install Helm, or set L8S_HELM"))?;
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
pub fn helm(
    settings: &Settings,
    args: impl IntoIterator<Item = impl Into<String>>,
    namespace: &str,
) -> Run {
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
