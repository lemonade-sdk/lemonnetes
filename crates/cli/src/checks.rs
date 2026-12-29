//! What `l8s status` checks beyond each part's readiness: pods that can't start, failed Jobs,
//! engines that aren't ready, hosts in trouble, the gateway's certificate, the hosts' clocks, the
//! custom resource definitions, and Helm; each problem with its fix.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::process::Command;

use control::crd::ModelDeployment;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::coordination::v1::Lease;
use k8s_openapi::api::core::v1::{Event, Node, Pod};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use k8s_openapi::jiff::Timestamp;
use kube::api::{ListParams, LogParams};
use kube::{Api, Client, ResourceExt};
use serde_json::Value;

use crate::config::Settings;
use crate::install::check_helm_version;
use crate::plan::is_ready;
use crate::redact::redact;
use crate::status::why_not_ready;

const TROUBLESHOOTING: &str = "docs/playbooks/troubleshooting.md";

/// A host's clock further from the API server's than this.
const SKEW_SECONDS: i64 = 30;

/// How long before the gateway's certificate expires `l8s status` warns, as cert-manager renews
/// a 90-day certificate 30 days before; for one cert-manager renews, a week.
const EXPIRY_WARNING_DAYS: i64 = 30;
const CERT_MANAGER_WARNING_DAYS: i64 = 7;

/// What to do when Lemonade's own container runs out of memory, the one container that loads models.
const LEMONADE_OOM: &str = "its container ran out of memory, as when Lemonade sizes a model's context past the pod's limit: set a smaller one (docs/playbooks/troubleshooting.md, \"The pod restarts when it loads a model\")";

/// What a pod's reasons and messages, or its events, say, and what to do; the first that matches
/// is given. Never matched against a log, whose words are an app's own.
const ADVICE: [(&str, &str); 11] = [
    (
        "Insufficient memory",
        "no host has the memory the pod requests free: free some, or make engines smaller (docs/playbooks/models.md, \"Size engines\")",
    ),
    (
        "Insufficient cpu",
        "no host has the CPU the pod requests free: free some, or lower its request",
    ),
    (
        "Insufficient ",
        "no host offers that device free: check that its device plugin runs, and the node offers it (docs/playbooks/troubleshooting.md, \"The pod stays Pending\")",
    ),
    (
        "OOMKilled",
        "its container ran out of memory, past its memory limit or its host's: raise the limit in the release's values, or free memory on the host",
    ),
    (
        "UnexpectedAdmissionError",
        "the kubelet admitted it before the device plugin offered the GPU again, after a reboot; a replacement runs: kubectl -n {namespace} delete pod -l app.kubernetes.io/component=lemonade --field-selector=status.phase=Failed",
    ),
    (
        "ImagePull",
        "the host can't pull the image: check its network and proxy (docs/playbooks/lemonade-on-kubernetes.md, \"Behind a corporate proxy\"), and the image's name",
    ),
    (
        "ErrImageNeverPull",
        "the image isn't on the host, and the pod may not pull it: import it there",
    ),
    ("were unschedulable", "its host is cordoned: see it above"),
    (
        "untolerated taint",
        "a host is tainted, as a cordoned or full one is: kubectl describe node says why",
    ),
    (
        "didn't match Pod's node affinity/selector",
        "no host matches where the pod must run, such as an engine's host that isn't in the cluster: kubectl get nodes lists them",
    ),
    (
        "unbound immediate PersistentVolumeClaims",
        "its volume isn't bound: kubectl -n {namespace} get pvc says why",
    ),
];

/// One thing `l8s status` found wrong, in plain words with its fix; a failing one makes it exit 1
/// even when every part is ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub failing: bool,
    pub text: String,
}

impl Problem {
    fn new(text: String) -> Self {
        Self {
            failing: false,
            text,
        }
    }
}

/// The problems as `l8s status` prints them under its tables; nothing when there are none.
pub struct Problems<'a>(pub &'a [Problem]);

impl fmt::Display for Problems<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return Ok(());
        }
        f.write_str("Problems:\n")?;
        for problem in self.0 {
            writeln!(f, "- {}", problem.text)?;
        }
        Ok(())
    }
}

/// What to do about `text`, from [`ADVICE`].
pub fn advice(text: &str, namespace: &str) -> Option<String> {
    ADVICE
        .iter()
        .find(|(said, _)| text.contains(said))
        .map(|(_, fix)| fix.replace("{namespace}", namespace))
}

/// `text`, then what to do about it, if [`ADVICE`] knows, else `otherwise`.
fn with_advice(text: &str, namespace: &str, otherwise: Option<String>) -> String {
    match advice(text, namespace).or(otherwise) {
        Some(fix) => format!("{}; {fix}", text.trim_end_matches('.')),
        None => text.to_owned(),
    }
}

/// Every check that reads the cluster, each skipped if it can't read what it needs.
pub async fn problems(client: Client, settings: &Settings, nodes: &[Node]) -> Vec<Problem> {
    let (pods, jobs, engines, skew, definitions) = tokio::join!(
        pod_problems(client.clone(), settings),
        job_problems(client.clone(), settings),
        engine_problems(client.clone(), settings),
        clock_problems(client.clone(), nodes),
        definition_problems(client),
    );
    let mut found = node_problems(nodes);
    found.extend(pods.unwrap_or_default());
    found.extend(jobs.unwrap_or_default());
    found.extend(engines.unwrap_or_default());
    found.extend(skew.unwrap_or_default());
    found.extend(definitions.unwrap_or_default());
    found.extend(helm_problem(settings));
    found
}

/// Each host that isn't Ready, is short of memory, disk, or process IDs, or is cordoned.
pub fn node_problems(nodes: &[Node]) -> Vec<Problem> {
    let mut found = Vec::new();
    for node in nodes {
        let name = node.name_any();
        let conditions = node
            .status
            .iter()
            .flat_map(|s| s.conditions.iter().flatten());
        for condition in conditions {
            let message = condition
                .message
                .as_deref()
                .unwrap_or("no reason given")
                .trim_end_matches('.');
            match (condition.type_.as_str(), condition.status.as_str()) {
                ("Ready", "True") => {}
                ("Ready", _) => found.push(Problem::new(format!(
                    "Host {name} isn't Ready: {message}; its engines get no requests until it is"
                ))),
                ("MemoryPressure", "True") => found.push(Problem::new(format!(
                    "Host {name} is short of memory: {message}"
                ))),
                ("DiskPressure", "True") => found.push(Problem::new(format!(
                    "Host {name} is short of disk: {message}; see {TROUBLESHOOTING}, \"The host's disk fills up\""
                ))),
                ("PIDPressure", "True") => found.push(Problem::new(format!(
                    "Host {name} is short of process IDs: {message}"
                ))),
                _ => {}
            }
        }
        if node.spec.as_ref().and_then(|s| s.unschedulable) == Some(true) {
            found.push(Problem::new(format!(
                "Host {name} is cordoned, so no new pod starts there: kubectl uncordon {name}, once it's fit"
            )));
        }
    }
    found
}

/// When an event last happened, by whichever of its times its reporter set.
pub fn event_time(event: &Event) -> Option<Timestamp> {
    // A repeated event's series keeps its last time, where its eventTime stays its first.
    event
        .series
        .as_ref()
        .and_then(|s| s.last_observed_time.as_ref())
        .map(|t| t.0)
        .or_else(|| event.last_timestamp.as_ref().map(|t| t.0))
        .or_else(|| event.event_time.as_ref().map(|t| t.0))
        .or_else(|| event.metadata.creation_timestamp.as_ref().map(|t| t.0))
}

/// The newest warning about each object, by its kind and name, but the probes' own, which a
/// starting pod gets before it's ready.
pub fn newest_warnings(events: &[Event]) -> BTreeMap<(String, String), &Event> {
    let mut newest: BTreeMap<(String, String), &Event> = BTreeMap::new();
    for event in events {
        if event.type_.as_deref() != Some("Warning") || event.reason.as_deref() == Some("Unhealthy")
        {
            continue;
        }
        let key = (
            event.involved_object.kind.clone().unwrap_or_default(),
            event.involved_object.name.clone().unwrap_or_default(),
        );
        let newer = newest
            .get(&key)
            .is_none_or(|kept| event_time(kept) <= event_time(event));
        if newer {
            newest.insert(key, event);
        }
    }
    newest
}

/// Whether `pod` is only on its way: scheduled, and each container not yet ready either running
/// or being created, as every pod is for a while.
fn settling(pod: &Pod) -> bool {
    let Some(status) = pod.status.as_ref() else {
        return true;
    };
    let unscheduled = status
        .conditions
        .iter()
        .flatten()
        .any(|c| c.type_ == "PodScheduled" && c.status == "False");
    let stuck = status
        .init_container_statuses
        .iter()
        .flatten()
        .chain(status.container_statuses.iter().flatten())
        .filter(|c| !c.ready)
        .any(|c| {
            let state = c.state.as_ref();
            let waiting = state
                .and_then(|s| s.waiting.as_ref())
                .and_then(|w| w.reason.as_deref());
            let terminated = state.and_then(|s| s.terminated.as_ref());
            c.restart_count > 0
                || terminated.is_some_and(|t| t.exit_code != 0)
                || waiting.is_some_and(|r| r != "ContainerCreating" && r != "PodInitializing")
        });
    !unscheduled && !stuck
}

/// Why `pod` can't start, with the newest warning about it, and what to do; none for a pod that's
/// ready, done, or only on its way, a failed Job's, which its Job's problem covers, or an evicted
/// pod its replica set replaced, whose Deployment's row says whether the replacement serves.
pub fn pod_problem(pod: &Pod, warning: Option<&Event>, namespace: &str) -> Option<Problem> {
    let status = pod.status.as_ref()?;
    let phase = status.phase.as_deref().unwrap_or_default();
    let ready = status
        .conditions
        .iter()
        .flatten()
        .any(|c| c.type_ == "Ready" && c.status == "True");
    let of_job = pod.owner_references().iter().any(|o| o.kind == "Job");
    let replaced = status.reason.as_deref() == Some("Evicted")
        && pod
            .owner_references()
            .iter()
            .any(|o| o.kind == "ReplicaSet");
    if ready || phase == "Succeeded" || (phase == "Failed" && (of_job || replaced)) {
        return None;
    }
    let scheduled = status
        .conditions
        .iter()
        .flatten()
        .any(|c| c.type_ == "PodScheduled" && c.status == "True");
    // A scheduler's warning from before the pod found its host is out of date, and one from before
    // the pod was made is about another of the same name.
    let created = pod.metadata.creation_timestamp.as_ref().map(|t| t.0);
    let warning = warning
        .filter(|e| !(scheduled && e.reason.as_deref() == Some("FailedScheduling")))
        .filter(|e| created.is_none_or(|created| event_time(e) >= Some(created)))
        .map(|e| {
            format!(
                "{}: {}",
                e.reason.as_deref().unwrap_or("Warning"),
                e.message.as_deref().unwrap_or_default().trim()
            )
        });
    let why = if phase == "Failed" {
        format!(
            "failed: {}: {}",
            status.reason.as_deref().unwrap_or("no reason given"),
            status.message.as_deref().unwrap_or_default()
        )
    } else if settling(pod) {
        warning.clone()?
    } else {
        why_not_ready(pod).or_else(|| warning.clone())?
    };
    let mut text = format!("Pod {}: {}", pod.name_any(), why.trim_end_matches('.'));
    if let Some(warning) =
        warning.filter(|w| !why.contains(w.split_once(": ").map_or(w.as_str(), |(_, m)| m)))
    {
        text = format!("{text}; {}", warning.trim_end_matches('.'));
    }
    // An unscheduled pod has no log yet.
    let unscheduled = status
        .conditions
        .iter()
        .flatten()
        .any(|c| c.type_ == "PodScheduled" && c.status == "False");
    let logs = if unscheduled {
        format!(
            "kubectl -n {namespace} describe pod {} says more",
            pod.name_any()
        )
    } else {
        match pod
            .labels()
            .get("app.kubernetes.io/component")
            .map(String::as_str)
        {
            Some(part @ ("lemonade" | "gateway" | "download")) => {
                format!("l8s logs {part} says why")
            }
            _ => format!(
                "kubectl -n {namespace} logs {} --all-containers says why",
                pod.name_any()
            ),
        }
    };
    let lemonade_oom = pod
        .labels()
        .get("app.kubernetes.io/component")
        .map(String::as_str)
        == Some("lemonade")
        && status.container_statuses.iter().flatten().any(|c| {
            c.name == "lemonade"
                && c.last_state
                    .as_ref()
                    .and_then(|s| s.terminated.as_ref())
                    .and_then(|t| t.reason.as_deref())
                    == Some("OOMKilled")
        });
    if lemonade_oom {
        return Some(Problem::new(format!(
            "{}; {LEMONADE_OOM}",
            text.trim_end_matches('.')
        )));
    }
    Some(Problem::new(with_advice(&text, namespace, Some(logs))))
}

async fn pod_problems(client: Client, settings: &Settings) -> Result<Vec<Problem>, String> {
    let namespace = &settings.namespace;
    let selector = format!("app.kubernetes.io/instance={}", settings.release);
    let pods = Api::<Pod>::namespaced(client.clone(), namespace)
        .list(&ListParams::default().labels(&selector))
        .await
        .map_err(|e| e.to_string())?;
    let events = Api::<Event>::namespaced(client.clone(), namespace)
        .list(&ListParams::default().fields("type=Warning"))
        .await
        .map_err(|e| e.to_string())?;
    let warnings = newest_warnings(&events.items);
    let deployments = Api::<Deployment>::namespaced(client, namespace)
        .list(&ListParams::default().labels(&selector))
        .await
        .map_err(|e| e.to_string())?;
    let podless = deployments
        .items
        .iter()
        .filter_map(|d| podless(d, &pods.items, &warnings, namespace));
    Ok(pods
        .items
        .iter()
        .filter_map(|pod| {
            let warning = warnings.get(&("Pod".to_owned(), pod.name_any())).copied();
            pod_problem(pod, warning, namespace)
        })
        .chain(podless)
        .collect())
}

/// Why `deployment`, which asks for a pod, has none: its `ReplicaSets`' newest warning, such as
/// a pod Pod Security or a quota refused; none while it has a pod that hasn't ended, or no warning.
pub fn podless(
    deployment: &Deployment,
    pods: &[Pod],
    warnings: &BTreeMap<(String, String), &Event>,
    namespace: &str,
) -> Option<Problem> {
    let name = deployment.name_any();
    let prefix = format!("{name}-");
    if deployment.spec.replicas == Some(0) {
        return None;
    }
    // A ReplicaSet is named for its Deployment and a hash, so lemonade's aren't lemonade-gateway's.
    let of_its_sets = |kind: &str, owner: &str| {
        kind == "ReplicaSet"
            && owner
                .strip_prefix(&prefix)
                .is_some_and(|hash| !hash.contains('-'))
    };
    let has_pod = pods.iter().any(|p| {
        let phase = p.status.as_ref().and_then(|s| s.phase.as_deref());
        !matches!(phase, Some("Failed" | "Succeeded"))
            && p.owner_references()
                .iter()
                .any(|o| of_its_sets(&o.kind, &o.name))
    });
    if has_pod {
        return None;
    }
    let warning = warnings
        .iter()
        .filter(|((kind, owner), _)| of_its_sets(kind, owner))
        .map(|(_, event)| *event)
        .max_by_key(|event| event_time(event))?;
    let text = format!(
        "Deployment {name} has no pod: {}: {}",
        warning.reason.as_deref().unwrap_or("Warning"),
        warning
            .message
            .as_deref()
            .unwrap_or_default()
            .trim()
            .trim_end_matches('.')
    );
    let otherwise = format!("kubectl -n {namespace} describe deployment {name} says more");
    Some(Problem::new(with_advice(&text, namespace, Some(otherwise))))
}

/// The line of a failed Job's `log` that says why: the last of l8s's own, with the line before it
/// when it points there, else the last line.
pub fn why_failed(log: &str) -> Option<String> {
    // Progress bars redraw with carriage returns.
    let lines: Vec<&str> = log
        .split(['\n', '\r'])
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect();
    let Some(at) = lines.iter().rposition(|l| l.starts_with("l8s: ")) else {
        return lines.last().map(|l| (*l).to_owned());
    };
    let own = lines.get(at)?;
    let before = at
        .checked_sub(1)
        .and_then(|i| lines.get(i))
        .filter(|_| own.contains("gives above"));
    Some(match before {
        Some(before) => format!("{before}; {own}"),
        None => (*own).to_owned(),
    })
}

/// A failed Job's problem: when it failed, and the line of its `log` that says why, masked, since
/// people paste this into issues and a proxy's URL in a log can hold its password; then what to do.
pub fn job_problem(
    name: &str,
    failed_at: Option<Timestamp>,
    log: Option<&str>,
    namespace: &str,
) -> Problem {
    let when = failed_at.map_or(String::new(), |t| {
        format!(" at {}", t.strftime("%Y-%m-%d %H:%M UTC"))
    });
    let line = log.and_then(why_failed).map(|line| redact(&line));
    let fix = if line
        .as_deref()
        .is_some_and(|l| l.contains("Couldn't resolve host"))
    {
        format!(
            "pods can't resolve names, even if the host can ({TROUBLESHOOTING}, \"The download Job fails with \"Couldn't resolve host name\"\")"
        )
    } else if name.ends_with("-download") || name.contains("-build-") {
        format!(
            "fix the values and upgrade again, or roll back ({TROUBLESHOOTING}, \"An install, upgrade, or rollback fails on a hook\")"
        )
    } else {
        format!("kubectl -n {namespace} logs job/{name} shows its log")
    };
    Problem::new(match line {
        Some(line) => format!(
            "Job {name} failed{when}: {}; {fix}",
            line.trim_end_matches('.')
        ),
        None => format!("Job {name} failed{when}; {fix}"),
    })
}

/// Whether `job` ran out of retries.
fn has_failed(job: &Job) -> bool {
    let status = job.status.as_ref();
    status
        .and_then(|s| s.conditions.as_ref())
        .is_some_and(|c| c.iter().any(|c| c.type_ == "Failed" && c.status == "True"))
}

async fn job_problems(client: Client, settings: &Settings) -> Result<Vec<Problem>, String> {
    let namespace = &settings.namespace;
    let selector = format!("app.kubernetes.io/instance={}", settings.release);
    let jobs = Api::<Job>::namespaced(client.clone(), namespace)
        .list(&ListParams::default().labels(&selector))
        .await
        .map_err(|e| e.to_string())?;
    let pods: Api<Pod> = Api::namespaced(client, namespace);
    let mut found = Vec::new();
    for job in jobs.items.iter().filter(|j| has_failed(j)) {
        let name = job.name_any();
        let listed = pods
            .list(&ListParams::default().labels(&format!("batch.kubernetes.io/job-name={name}")))
            .await
            .map_err(|e| e.to_string())?;
        let newest = listed.items.iter().max_by(|a, b| {
            a.metadata
                .creation_timestamp
                .cmp(&b.metadata.creation_timestamp)
        });
        // The container that ended in failure, an init container's with several hosts.
        let container = newest.and_then(|pod| {
            let status = pod.status.as_ref()?;
            status
                .init_container_statuses
                .iter()
                .flatten()
                .chain(status.container_statuses.iter().flatten())
                .find(|c| {
                    let ended = c.state.as_ref().and_then(|s| s.terminated.as_ref());
                    ended.is_some_and(|t| t.exit_code != 0)
                })
                .map(|c| (pod.name_any(), c.name.clone()))
        });
        let log = match container {
            Some((pod, container)) => pods
                .logs(
                    &pod,
                    &LogParams {
                        container: Some(container),
                        tail_lines: Some(100),
                        ..LogParams::default()
                    },
                )
                .await
                .ok(),
            None => None,
        };
        let failed_at = job
            .status
            .iter()
            .flat_map(|s| s.conditions.iter().flatten())
            .find(|c| c.type_ == "Failed")
            .and_then(|c| c.last_transition_time.as_ref())
            .map(|t| t.0);
        found.push(job_problem(&name, failed_at, log.as_deref(), namespace));
    }
    Ok(found)
}

/// Why `engine` isn't ready, from its `Accepted` and `Ready` conditions, and what to do.
pub fn engine_problem(engine: &ModelDeployment) -> Option<Problem> {
    let name = engine.name_any();
    let node = &engine.spec.node;
    let conditions = engine
        .status
        .as_ref()
        .map_or_default(|s| s.conditions.as_slice());
    let of = |kind: &str| conditions.iter().find(|c| c.type_ == kind);
    if of("Ready").is_some_and(|c| c.status == "True") {
        return None;
    }
    let refused = of("Accepted").filter(|c| c.status != "True");
    let Some(condition) = refused.or_else(|| of("Ready")) else {
        return Some(Problem::new(format!(
            "Engine {name} on {node}: the gateway hasn't judged it yet; until it runs, no engine gets requests"
        )));
    };
    let fix = match condition.reason.as_str() {
        "ModelNotFound" => {
            "declare its model in models (docs/playbooks/models.md, \"Declare models\")".to_owned()
        }
        "DuplicateModelName" => "give each Model its own served name".to_owned(),
        "NodeNotFound" => {
            "kubectl get nodes lists the hosts; give the engine one of them".to_owned()
        }
        "NodeNotReady" => format!("see host {node} above"),
        "NodeCordoned" => format!("kubectl uncordon {node}, once it's fit"),
        "NoEndpointSlices" | "EndpointNotReady" => format!(
            "its Lemonade on {node} isn't ready: see its row above, or l8s logs lemonade --host {node}"
        ),
        _ => String::new(),
    };
    let message = if condition.message.is_empty() {
        String::new()
    } else {
        format!(": {}", condition.message)
    };
    let text = format!("Engine {name} on {node}: {}{message}", condition.reason);
    Some(Problem::new(if fix.is_empty() {
        text
    } else {
        format!("{text}; {fix}")
    }))
}

async fn engine_problems(client: Client, settings: &Settings) -> Result<Vec<Problem>, String> {
    let engines = crate::status::list_kind(
        &Api::<ModelDeployment>::namespaced(client, &settings.namespace),
        "ModelDeployments",
    )
    .await?;
    Ok(engines.iter().filter_map(engine_problem).collect())
}

/// Each Ready host whose clock runs more than [`SKEW_SECONDS`] from the API server's: its
/// kubelet stamps its lease's `renewTime` by its own clock, and the API server stamps the same
/// write's `managedFields` time by its own.
pub fn skew(nodes: &[Node], leases: &[Lease]) -> Vec<Problem> {
    let ready: BTreeSet<String> = nodes
        .iter()
        .filter(|n| is_ready(n))
        .map(ResourceExt::name_any)
        .collect();
    leases
        .iter()
        .filter(|l| ready.contains(&l.name_any()))
        .filter_map(|lease| {
            let renewed = lease.spec.as_ref()?.renew_time.as_ref()?.0.as_second();
            let written = lease
                .metadata
                .managed_fields
                .iter()
                .flatten()
                // The writer of renewTime, whatever its manager is called.
                .filter(|f| {
                    f.fields_v1
                        .as_ref()
                        .and_then(|owned| owned.0.get("f:spec")?.get("f:renewTime"))
                        .is_some()
                })
                .filter_map(|f| Some(f.time.as_ref()?.0.as_second()))
                .max()?;
            let ahead = renewed - written;
            (ahead.abs() > SKEW_SECONDS).then(|| {
                let way = if ahead > 0 { "ahead of" } else { "behind" };
                Problem::new(format!(
                    "Host {}'s clock runs about {} s {way} the API server's. Keys expire and certificates start by them, and logs compare them: sync every host to the same time server (docs/playbooks/several-hosts.md, \"Set up the hosts\")",
                    lease.name_any(),
                    ahead.abs()
                ))
            })
        })
        .collect()
}

async fn clock_problems(client: Client, nodes: &[Node]) -> Result<Vec<Problem>, String> {
    let leases = Api::<Lease>::namespaced(client, "kube-node-lease")
        .list(&ListParams::default())
        .await
        .map_err(|e| e.to_string())?;
    Ok(skew(nodes, &leases.items))
}

/// Each field path of a custom resource definition's schemas, such as `v1alpha1 spec.node`.
fn fields(definition: &CustomResourceDefinition) -> BTreeSet<String> {
    fn walk(schema: &Value, path: &str, found: &mut BTreeSet<String>) {
        if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
            for (name, property) in properties {
                let path = if path.ends_with(' ') {
                    format!("{path}{name}")
                } else {
                    format!("{path}.{name}")
                };
                found.insert(path.clone());
                walk(property, &path, found);
            }
        }
        if let Some(items) = schema.get("items") {
            walk(items, &format!("{path}[]"), found);
        }
    }
    let mut found = BTreeSet::new();
    for version in &definition.spec.versions {
        let schema = version
            .schema
            .as_ref()
            .and_then(|s| serde_json::to_value(&s.open_api_v3_schema).ok())
            .unwrap_or_default();
        walk(&schema, &format!("{} ", version.name), &mut found);
    }
    found
}

/// The fields of `ours` that the cluster's definition, `theirs`, lacks.
pub fn missing_fields(
    ours: &CustomResourceDefinition,
    theirs: &CustomResourceDefinition,
) -> Vec<String> {
    let have = fields(theirs);
    fields(ours)
        .into_iter()
        .filter(|f| !have.contains(f))
        .collect()
}

async fn definition_problems(client: Client) -> Result<Vec<Problem>, String> {
    let api: Api<CustomResourceDefinition> = Api::all(client);
    let mut stale = Vec::new();
    for ours in control::crd::definitions() {
        let name = ours.name_any();
        let kind = &ours.spec.names.kind;
        match api.get_opt(&name).await.map_err(|e| e.to_string())? {
            None => stale.push(format!("{kind} isn't defined")),
            Some(theirs) => {
                let missing = missing_fields(&ours, &theirs);
                if let Some(first) = missing.first() {
                    let more = match missing.len() {
                        1 => String::new(),
                        n => format!(" and {} more", n - 1),
                    };
                    stale.push(format!("{kind} lacks {first}{more}"));
                }
            }
        }
    }
    if stale.is_empty() {
        return Ok(Vec::new());
    }
    Ok(vec![Problem::new(format!(
        "The cluster's custom resource definitions are older than this l8s's chart: {}. Helm installs them only once; l8s install, run again, applies the chart's",
        stale.join(", ")
    ))])
}

/// Helm older than l8s needs, if it runs at all: `l8s status` itself doesn't need it.
fn helm_problem(settings: &Settings) -> Option<Problem> {
    let output = Command::new(&settings.helm)
        .args(["version", "--short"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    check_helm_version(String::from_utf8_lossy(&output.stdout).trim())
        .err()
        .map(Problem::new)
}

/// The gateway's certificate's problem at `now`: expired, which fails `l8s status`, or soon to,
/// or past when the chart's own should be renewed.
pub fn certificate_problem(
    expires: i64,
    renew_after: Option<i64>,
    cert_manager: bool,
    secret: &str,
    now: Timestamp,
) -> Option<Problem> {
    let now = now.as_second();
    // The chart marks its own certificate with when to renew it; Helm never replaces one of yours.
    let fix = if renew_after.is_some() {
        format!(
            "upgrade for a new one ({TROUBLESHOOTING}, \"Apps fail with an expired certificate\")"
        )
    } else {
        format!("put a renewed certificate in Secret {secret}, then give apps its CA if it changed")
    };
    if expires <= now {
        return Some(Problem {
            failing: true,
            text: format!("The gateway's certificate has expired, so apps can't connect: {fix}"),
        });
    }
    let days = (expires - now) / 86_400;
    let warn = if cert_manager {
        CERT_MANAGER_WARNING_DAYS
    } else {
        EXPIRY_WARNING_DAYS
    };
    if days < warn || renew_after.is_some_and(|after| after <= now) {
        let when = if days == 0 {
            "within a day".to_owned()
        } else {
            format!("in {days} days")
        };
        let fix = if cert_manager {
            "check that cert-manager renews it: kubectl describe certificate".to_owned()
        } else {
            fix
        };
        return Some(Problem::new(format!(
            "The gateway's certificate expires {when}: {fix}"
        )));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pod(json: serde_json::Value) -> Pod {
        serde_json::from_value(json).unwrap()
    }

    fn warning(reason: &str, message: &str) -> Event {
        serde_json::from_value(serde_json::json!({
            "metadata": {"name": "e", "creationTimestamp": "2026-12-16T10:00:00Z"},
            "involvedObject": {"kind": "Pod", "name": "lemonade-0"},
            "type": "Warning", "reason": reason, "message": message
        }))
        .unwrap()
    }

    #[test]
    fn a_repeated_warning_is_as_new_as_its_series_last_saw_it() {
        let at = |reason: &str, first: &str, last: Option<&str>| -> Event {
            let mut event = serde_json::json!({
                "metadata": {"name": reason, "creationTimestamp": first},
                "involvedObject": {"kind": "Pod", "name": "lemonade-0"},
                "type": "Warning", "reason": reason, "message": reason,
                "eventTime": "2026-12-16T10:00:00.000000Z"
            });
            if let Some(last) = last {
                event["series"] = serde_json::json!({"count": 30, "lastObservedTime": last});
            }
            serde_json::from_value(event).unwrap()
        };
        let events = [
            at(
                "FailedMount",
                "2026-12-16T10:00:00Z",
                Some("2026-12-16T11:00:00.000000Z"),
            ),
            at("BackOff", "2026-12-16T10:30:00Z", None),
        ];
        let newest = newest_warnings(&events);
        assert_eq!(
            newest[&("Pod".to_owned(), "lemonade-0".to_owned())]
                .reason
                .as_deref(),
            Some("FailedMount")
        );
    }

    #[test]
    fn a_pod_short_of_memory_says_so_and_what_to_do() {
        let pending = pod(serde_json::json!({
            "metadata": {"name": "lemonade-0", "labels": {"app.kubernetes.io/component": "lemonade"}},
            "status": {"phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/1 nodes are available: 1 Insufficient memory."
            }]}
        }));
        let event = warning(
            "FailedScheduling",
            "0/1 nodes are available: 1 Insufficient memory.",
        );
        assert_eq!(
            pod_problem(&pending, Some(&event), "lemonade")
                .unwrap()
                .text,
            "Pod lemonade-0: not scheduled: 0/1 nodes are available: 1 Insufficient memory; no host has the memory the pod requests free: free some, or make engines smaller (docs/playbooks/models.md, \"Size engines\")"
        );
    }

    #[test]
    fn a_starting_pod_is_no_problem_until_a_warning_says_otherwise() {
        let creating = pod(serde_json::json!({
            "metadata": {"name": "lemonade-0"},
            "status": {"phase": "Pending", "containerStatuses": [{
                "name": "lemonade", "ready": false, "restartCount": 0, "image": "i", "imageID": "",
                "state": {"waiting": {"reason": "ContainerCreating"}}
            }]}
        }));
        assert_eq!(pod_problem(&creating, None, "lemonade"), None);
        let found_its_host = pod(serde_json::json!({
            "metadata": {"name": "lemonade-0"},
            "status": {"phase": "Pending",
                "conditions": [{"type": "PodScheduled", "status": "True"}],
                "containerStatuses": [{
                    "name": "lemonade", "ready": false, "restartCount": 0, "image": "i", "imageID": "",
                    "state": {"waiting": {"reason": "ContainerCreating"}}
                }]}
        }));
        let stale = warning(
            "FailedScheduling",
            "0/1 nodes are available: 1 Insufficient memory.",
        );
        assert_eq!(pod_problem(&found_its_host, Some(&stale), "lemonade"), None);
        let event = warning(
            "FailedMount",
            "MountVolume.SetUp failed for volume \"models\"",
        );
        assert_eq!(
            pod_problem(&creating, Some(&event), "lemonade")
                .unwrap()
                .text,
            "Pod lemonade-0: FailedMount: MountVolume.SetUp failed for volume \"models\"; kubectl -n lemonade logs lemonade-0 --all-containers says why"
        );
    }

    #[test]
    fn a_crashing_container_points_at_its_log_or_its_fix() {
        let crashing = |component: &str, container: &str, last: &str| {
            pod(serde_json::json!({
                "metadata": {"name": format!("lemonade-{component}-1"), "labels": {"app.kubernetes.io/component": component}},
                "status": {"phase": "Running", "containerStatuses": [{
                    "name": container, "ready": false, "restartCount": 3, "image": "i", "imageID": "",
                    "state": {"waiting": {"reason": "CrashLoopBackOff", "message": "back-off 40s"}},
                    "lastState": {"terminated": {"exitCode": 137, "reason": last}}
                }]}
            }))
        };
        assert_eq!(
            pod_problem(&crashing("gateway", "gateway", "Error"), None, "lemonade")
                .unwrap()
                .text,
            "Pod lemonade-gateway-1: gateway CrashLoopBackOff, last ended Error: back-off 40s; l8s logs gateway says why"
        );
        // Only Lemonade loads models, so only its own container's OOM points at a model's context.
        assert_eq!(
            pod_problem(
                &crashing("lemonade", "lemonade", "OOMKilled"),
                None,
                "lemonade"
            )
            .unwrap()
            .text,
            "Pod lemonade-lemonade-1: lemonade CrashLoopBackOff, last ended OOMKilled: back-off 40s; its container ran out of memory, as when Lemonade sizes a model's context past the pod's limit: set a smaller one (docs/playbooks/troubleshooting.md, \"The pod restarts when it loads a model\")"
        );
        for (component, container) in [("gateway", "gateway"), ("lemonade", "register")] {
            assert_eq!(
                pod_problem(
                    &crashing(component, container, "OOMKilled"),
                    None,
                    "lemonade"
                )
                .unwrap()
                .text,
                format!(
                    "Pod lemonade-{component}-1: {container} CrashLoopBackOff, last ended OOMKilled: back-off 40s; its container ran out of memory, past its memory limit or its host's: raise the limit in the release's values, or free memory on the host"
                )
            );
        }
    }

    #[test]
    fn a_warning_from_before_the_pod_was_made_is_another_pod_s() {
        let remade = pod(serde_json::json!({
            "metadata": {"name": "lemonade-registry-0", "creationTimestamp": "2026-12-16T11:00:00Z"},
            "status": {"phase": "Pending", "containerStatuses": [{
                "name": "registry", "ready": false, "restartCount": 0, "image": "i", "imageID": "",
                "state": {"waiting": {"reason": "ContainerCreating"}}
            }]}
        }));
        let old = warning(
            "FailedMount",
            "MountVolume.SetUp failed for volume \"data\"",
        );
        assert_eq!(pod_problem(&remade, Some(&old), "lemonade"), None);
    }

    #[test]
    fn a_pod_failed_after_a_reboot_says_how_to_clear_it() {
        let failed = pod(serde_json::json!({
            "metadata": {"name": "lemonade-1"},
            "status": {"phase": "Failed", "reason": "UnexpectedAdmissionError",
                       "message": "Allocate failed due to no healthy devices present"}
        }));
        assert_eq!(
            pod_problem(&failed, None, "ai").unwrap().text,
            "Pod lemonade-1: failed: UnexpectedAdmissionError: Allocate failed due to no healthy devices present; the kubelet admitted it before the device plugin offered the GPU again, after a reboot; a replacement runs: kubectl -n ai delete pod -l app.kubernetes.io/component=lemonade --field-selector=status.phase=Failed"
        );
    }

    #[test]
    fn an_evicted_pod_its_replica_set_replaced_is_no_problem() {
        let evicted = |owners: serde_json::Value| {
            pod(serde_json::json!({
                "metadata": {"name": "lemonade-gateway-6d4cf56db6-x", "ownerReferences": owners},
                "status": {"phase": "Failed", "reason": "Evicted",
                           "message": "The node was low on resource: ephemeral-storage. Threshold quantity: 100Gi, available: 99Gi. "}
            }))
        };
        let replica_set = serde_json::json!([{
            "apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "lemonade-gateway-6d4cf56db6", "uid": "u"
        }]);
        assert_eq!(pod_problem(&evicted(replica_set), None, "lemonade"), None);
        assert!(
            pod_problem(&evicted(serde_json::json!([])), None, "lemonade")
                .unwrap()
                .text
                .starts_with("Pod lemonade-gateway-6d4cf56db6-x: failed: Evicted: The node was low on resource: ephemeral-storage")
        );
    }

    #[test]
    fn a_deployment_whose_pods_are_refused_says_why() {
        let gateway: Deployment = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "lemonade-gateway"},
            "spec": {"replicas": 1, "selector": {}, "template": {}}
        }))
        .unwrap();
        let refused: Event = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "e", "creationTimestamp": "2026-12-16T10:00:00Z"},
            "involvedObject": {"kind": "ReplicaSet", "name": "lemonade-gateway-6d4cf56db6"},
            "type": "Warning", "reason": "FailedCreate",
            "message": "pods \"lemonade-gateway-6d4cf56db6-x\" is forbidden: violates PodSecurity \"restricted:latest\""
        }))
        .unwrap();
        let warnings = newest_warnings(std::slice::from_ref(&refused));
        assert_eq!(
            podless(&gateway, &[], &warnings, "lemonade").unwrap().text,
            "Deployment lemonade-gateway has no pod: FailedCreate: pods \"lemonade-gateway-6d4cf56db6-x\" is forbidden: violates PodSecurity \"restricted:latest\"; kubectl -n lemonade describe deployment lemonade-gateway says more"
        );
        let running = pod(serde_json::json!({
            "metadata": {"name": "lemonade-gateway-6d4cf56db6-y", "ownerReferences": [{
                "apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "lemonade-gateway-6d4cf56db6", "uid": "u"
            }]}
        }));
        assert_eq!(podless(&gateway, &[running], &warnings, "lemonade"), None);
        let evicted = pod(serde_json::json!({
            "metadata": {"name": "lemonade-gateway-6d4cf56db6-z", "ownerReferences": [{
                "apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "lemonade-gateway-6d4cf56db6", "uid": "u"
            }]},
            "status": {"phase": "Failed", "reason": "Evicted"}
        }));
        assert!(
            podless(&gateway, &[evicted], &warnings, "lemonade")
                .unwrap()
                .text
                .starts_with("Deployment lemonade-gateway has no pod: FailedCreate: ")
        );
        assert_eq!(podless(&gateway, &[], &BTreeMap::new(), "lemonade"), None);
        let lemonade: Deployment = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "lemonade"},
            "spec": {"replicas": 1, "selector": {}, "template": {}}
        }))
        .unwrap();
        assert_eq!(podless(&lemonade, &[], &warnings, "lemonade"), None);
    }

    #[test]
    fn a_failed_job_s_reason_is_its_last_l8s_line_with_lemonade_s_before_it() {
        let log = "Downloading model\nError: 404 Not Found: no such file\nl8s: Qwen didn't import, for the reason Lemonade gives above. Check its entry in models.\n";
        assert_eq!(
            why_failed(log).unwrap(),
            "Error: 404 Not Found: no such file; l8s: Qwen didn't import, for the reason Lemonade gives above. Check its entry in models."
        );
        assert_eq!(
            why_failed("curl: (6) Couldn't resolve host name\nl8s: Lemonade didn't start\n")
                .unwrap(),
            "l8s: Lemonade didn't start"
        );
        assert_eq!(
            why_failed("one\ncurl: (6) Couldn't resolve host name\n\n").unwrap(),
            "curl: (6) Couldn't resolve host name"
        );
        assert_eq!(why_failed(""), None);
        assert_eq!(
            why_failed("10%\r50%\r100%\rl8s: Lemonade didn't start\n").unwrap(),
            "l8s: Lemonade didn't start"
        );
    }

    fn engine(conditions: &serde_json::Value) -> ModelDeployment {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
            "kind": "ModelDeployment",
            "metadata": {"name": "lemonade-qwen-1"},
            "spec": {"node": "host-1", "model": "qwen", "trustedFor": [], "engineService": {"name": "lemonade"}},
            "status": {"conditions": conditions}
        }))
        .unwrap()
    }

    #[test]
    fn an_engine_that_isn_t_ready_gives_its_reason_and_its_fix() {
        let condition = |kind: &str, status: &str, reason: &str, message: &str| {
            serde_json::json!({"type": kind, "status": status, "reason": reason, "message": message,
                               "lastTransitionTime": "2026-12-16T00:00:00Z"})
        };
        assert_eq!(
            engine_problem(&engine(&serde_json::json!([
                condition("Accepted", "True", "Applied", "serves public sessions only"),
                condition(
                    "Ready",
                    "False",
                    "EndpointNotReady",
                    "Service lemonade has no ready endpoint"
                ),
            ])))
            .unwrap()
            .text,
            "Engine lemonade-qwen-1 on host-1: EndpointNotReady: Service lemonade has no ready endpoint; its Lemonade on host-1 isn't ready: see its row above, or l8s logs lemonade --host host-1"
        );
        assert_eq!(
            engine_problem(&engine(&serde_json::json!([
                condition(
                    "Accepted",
                    "False",
                    "ModelNotFound",
                    "spec.model names no Model in this namespace"
                ),
                condition("Ready", "False", "NotAccepted", ""),
            ])))
            .unwrap()
            .text,
            "Engine lemonade-qwen-1 on host-1: ModelNotFound: spec.model names no Model in this namespace; declare its model in models (docs/playbooks/models.md, \"Declare models\")"
        );
        assert_eq!(
            engine_problem(&engine(&serde_json::json!([condition(
                "Ready",
                "True",
                "EngineReady",
                ""
            ),]))),
            None
        );
    }

    fn node(name: &str, conditions: &serde_json::Value) -> Node {
        serde_json::from_value(serde_json::json!({
            "metadata": {"name": name},
            "spec": {"unschedulable": name == "host-3"},
            "status": {"conditions": conditions}
        }))
        .unwrap()
    }

    #[test]
    fn hosts_that_aren_t_ready_short_of_disk_or_cordoned_are_named() {
        let ready = serde_json::json!([{"type": "Ready", "status": "True"}]);
        let nodes = [
            node("host-1", &ready),
            node(
                "host-2",
                &serde_json::json!([
                    {"type": "Ready", "status": "Unknown", "message": "Kubelet stopped posting node status."},
                    {"type": "DiskPressure", "status": "True", "message": "kubelet has disk pressure"}
                ]),
            ),
            node("host-3", &ready),
        ];
        let found: Vec<String> = node_problems(&nodes).into_iter().map(|p| p.text).collect();
        assert_eq!(
            found,
            [
                "Host host-2 isn't Ready: Kubelet stopped posting node status; its engines get no requests until it is",
                "Host host-2 is short of disk: kubelet has disk pressure; see docs/playbooks/troubleshooting.md, \"The host's disk fills up\"",
                "Host host-3 is cordoned, so no new pod starts there: kubectl uncordon host-3, once it's fit",
            ]
        );
    }

    #[test]
    fn a_host_whose_kubelet_stamps_times_far_from_the_api_server_s_is_skewed() {
        let ready = serde_json::json!([{"type": "Ready", "status": "True"}]);
        let nodes = [node("host-1", &ready), node("host-2", &ready)];
        let lease = |name: &str, renewed: &str, written: &str| -> Lease {
            serde_json::from_value(serde_json::json!({
                "metadata": {"name": name, "namespace": "kube-node-lease", "managedFields": [
                    {"manager": "kube-controller-manager", "operation": "Update", "time": "2026-12-16T11:00:00Z",
                     "fieldsType": "FieldsV1", "fieldsV1": {"f:metadata": {"f:ownerReferences": {}}}},
                    {"manager": "k3s", "operation": "Update", "time": written,
                     "fieldsType": "FieldsV1", "fieldsV1": {"f:spec": {"f:holderIdentity": {}, "f:renewTime": {}}}}
                ]},
                "spec": {"holderIdentity": name, "renewTime": renewed}
            }))
            .unwrap()
        };
        // A renewal written late, as a stalled kubelet's is, is no skew: both clocks agree on it.
        let late = [
            lease(
                "host-1",
                "2026-12-16T10:00:00.400000Z",
                "2026-12-16T10:00:00Z",
            ),
            lease(
                "host-2",
                "2026-12-16T09:59:20.100000Z",
                "2026-12-16T09:59:20Z",
            ),
        ];
        assert_eq!(skew(&nodes, &late), Vec::new());
        let apart = [
            lease(
                "host-1",
                "2026-12-16T10:00:00.400000Z",
                "2026-12-16T10:00:00Z",
            ),
            lease(
                "host-2",
                "2026-12-16T10:01:30.000000Z",
                "2026-12-16T10:00:00Z",
            ),
        ];
        let found = skew(&nodes, &apart);
        assert_eq!(found.len(), 1);
        assert!(
            found[0]
                .text
                .starts_with("Host host-2's clock runs about 90 s ahead of the API server's."),
            "{found:?}"
        );
    }

    #[test]
    fn a_definition_missing_a_field_of_the_chart_s_is_older() {
        let ours = control::crd::definitions()
            .into_iter()
            .find(|d| d.spec.names.kind == "ModelDeployment")
            .unwrap();
        assert_eq!(missing_fields(&ours, &ours), Vec::<String>::new());
        let mut theirs = serde_json::to_value(&ours).unwrap();
        theirs["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]
            ["properties"]
            .as_object_mut()
            .unwrap()
            .remove("engineService");
        let theirs: CustomResourceDefinition = serde_json::from_value(theirs).unwrap();
        assert_eq!(
            missing_fields(&ours, &theirs),
            [
                "v1alpha1 spec.engineService",
                "v1alpha1 spec.engineService.name"
            ]
        );
    }

    #[test]
    fn an_expired_certificate_fails_and_one_close_to_it_warns() {
        let now = Timestamp::from_second(1_800_000_000).unwrap();
        let day = 86_400;
        let chart_s = Some(1_800_000_000 + 300 * day);
        let problem = |expires: i64, renew_after: Option<i64>, cert_manager: bool| {
            certificate_problem(
                expires,
                renew_after,
                cert_manager,
                "lemonade-gateway-tls",
                now,
            )
        };
        let expired = problem(1_800_000_000 - day, chart_s, false).unwrap();
        assert!(expired.failing);
        assert_eq!(
            expired.text,
            "The gateway's certificate has expired, so apps can't connect: upgrade for a new one (docs/playbooks/troubleshooting.md, \"Apps fail with an expired certificate\")"
        );
        let soon = problem(1_800_000_000 + 12 * day, chart_s, false).unwrap();
        assert!(!soon.failing);
        assert!(
            soon.text
                .starts_with("The gateway's certificate expires in 12 days: upgrade")
        );
        assert_eq!(problem(1_800_000_000 + 12 * day, None, true), None);
        assert_eq!(problem(1_800_000_000 + 400 * day, chart_s, false), None);
        assert!(problem(1_800_000_000 + 400 * day, Some(1_800_000_000 - day), false).is_some());
    }

    #[test]
    fn your_own_certificate_is_renewed_in_your_secret_not_by_an_upgrade() {
        let now = Timestamp::from_second(1_800_000_000).unwrap();
        let expired = certificate_problem(1_800_000_000 - 1, None, false, "our-tls", now).unwrap();
        assert!(expired.failing);
        assert_eq!(
            expired.text,
            "The gateway's certificate has expired, so apps can't connect: put a renewed certificate in Secret our-tls, then give apps its CA if it changed"
        );
    }

    #[test]
    fn a_failed_job_says_when_and_why_with_passwords_and_keys_masked() {
        let at = Timestamp::from_second(1_797_422_400).unwrap();
        let log = "Downloading\ncurl: (56) CONNECT via http://alice:hunter2@proxy.example:3128 failed: l8s-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
        assert_eq!(
            job_problem("lemonade-download", Some(at), Some(log), "lemonade").text,
            format!(
                "Job lemonade-download failed at {}: curl: (56) CONNECT via http://<redacted>@proxy.example:3128 failed: <redacted>; fix the values and upgrade again, or roll back (docs/playbooks/troubleshooting.md, \"An install, upgrade, or rollback fails on a hook\")",
                at.strftime("%Y-%m-%d %H:%M UTC")
            )
        );
        assert!(
            job_problem(
                "lemonade-download",
                None,
                Some("curl: (6) Couldn't resolve host name huggingface.co\n"),
                "lemonade"
            )
            .text
            .ends_with("\"The download Job fails with \"Couldn't resolve host name\"\")")
        );
        assert_eq!(
            job_problem("lemonade-stop", None, None, "ai").text,
            "Job lemonade-stop failed; kubectl -n ai logs job/lemonade-stop shows its log"
        );
        // Lemonade's own words never pick the scheduler's advice.
        assert!(
            !job_problem(
                "lemonade-download",
                None,
                Some("Insufficient memory to load model\n"),
                "lemonade"
            )
            .text
            .contains("Size engines")
        );
    }

    #[test]
    fn problems_list_under_their_heading_and_a_healthy_install_prints_none() {
        let found = [Problem::new("Host host-2 is cordoned".to_owned())];
        assert_eq!(
            Problems(&found).to_string(),
            "Problems:\n- Host host-2 is cordoned\n"
        );
        assert_eq!(Problems(&[]).to_string(), "");
        assert_eq!(advice("nothing known", "lemonade"), None);
    }
}
