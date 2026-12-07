//! `l8s status`, `l8s env`, `l8s logs`, and `l8s forward`: what runs, how apps reach it, and why
//! it isn't ready.

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::PathBuf;

use control::crd::{Model, ModelDeployment, ResourceStatus};
use futures::{AsyncBufReadExt, TryStreamExt};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Node, Pod, Secret, Service};
use kube::api::{ListParams, LogParams};
use kube::{Api, Client, ResourceExt};
use tokio::net::TcpListener;

use crate::config::Settings;
use crate::install::Os;
use crate::people::table;
use crate::plan::is_ready;

/// The `Ready` condition's message when it isn't `True`.
pub fn condition(status: Option<&ResourceStatus>, kind: &str) -> Result<(), String> {
    let found = status
        .into_iter()
        .flat_map(|s| &s.conditions)
        .find(|c| c.type_ == kind);
    match found {
        Some(c) if c.status == "True" => Ok(()),
        Some(c) => Err(c.message.clone()),
        None => Err("not yet seen by the gateway".to_owned()),
    }
}

fn selector(settings: &Settings, component: &str) -> String {
    format!(
        "app.kubernetes.io/name=l8s,app.kubernetes.io/instance={},app.kubernetes.io/component={component}",
        settings.release
    )
}

/// Why `pod` isn't ready: its scheduling, or a container's waiting or last ending.
pub fn why_not_ready(pod: &Pod) -> Option<String> {
    let status = pod.status.as_ref()?;
    let unscheduled = status
        .conditions
        .iter()
        .flatten()
        .find(|c| c.type_ == "PodScheduled" && c.status == "False");
    if let Some(c) = unscheduled {
        return Some(format!(
            "not scheduled: {}",
            c.message.as_deref().unwrap_or("no reason given")
        ));
    }
    let containers = status
        .init_container_statuses
        .iter()
        .flatten()
        .chain(status.container_statuses.iter().flatten());
    for container in containers.filter(|c| !c.ready) {
        let state = container.state.as_ref();
        if let Some(waiting) = state.and_then(|s| s.waiting.as_ref()) {
            let reason = waiting.reason.as_deref().unwrap_or("waiting");
            let last = container
                .last_state
                .as_ref()
                .and_then(|s| s.terminated.as_ref())
                .and_then(|t| t.reason.as_deref())
                .map_or(String::new(), |r| format!(", last ended {r}"));
            let message = waiting
                .message
                .as_deref()
                .map_or(String::new(), |m| format!(": {m}"));
            return Some(format!("{} {reason}{last}{message}", container.name));
        }
        if state.and_then(|s| s.running.as_ref()).is_some() {
            return Some(format!("{} is starting", container.name));
        }
    }
    None
}

/// Each part's table, and whether every part is ready.
pub async fn status(client: Client, settings: &Settings) -> Result<(String, bool), String> {
    let (hosts, hosts_ready) = hosts(client.clone()).await?;
    let (parts, parts_ready) = parts(client.clone(), settings).await?;
    let (engines, engines_ready) = engines(client, settings).await;
    Ok((
        [hosts, parts, engines]
            .into_iter()
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        hosts_ready && parts_ready && engines_ready,
    ))
}

async fn hosts(client: Client) -> Result<(String, bool), String> {
    let mut ready = true;
    let nodes = Api::<Node>::all(client)
        .list(&ListParams::default())
        .await
        .map_err(|e| format!("listing Nodes: {e}"))?;
    let mut rows = vec![["HOST", "READY", "DEVICES"].map(str::to_owned)];
    for node in &nodes {
        let devices = node
            .status
            .as_ref()
            .and_then(|s| s.allocatable.as_ref())
            .into_iter()
            .flatten()
            .filter(|(name, _)| name.contains('/') && !name.starts_with("hugepages"))
            .map(|(name, count)| format!("{name}: {}", count.0))
            .collect::<Vec<_>>()
            .join(", ");
        ready &= is_ready(node);
        rows.push([
            node.metadata.name.clone().unwrap_or_default(),
            if is_ready(node) { "yes" } else { "no" }.to_owned(),
            devices,
        ]);
    }
    Ok((table(&rows), ready))
}

async fn parts(client: Client, settings: &Settings) -> Result<(String, bool), String> {
    let mut ready = true;
    let namespace = &settings.namespace;
    let deployments: Api<Deployment> = Api::namespaced(client.clone(), namespace);
    let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let mut rows = vec![["PART", "READY", "WHY NOT"].map(str::to_owned)];
    // One Lemonade, or with several hosts, one per host, each selecting its pods by its host.
    let lemonade = selector(settings, "lemonade");
    let mut parts: Vec<(String, Deployment, String)> = deployments
        .list(&ListParams::default().labels(&lemonade))
        .await
        .map_err(|e| format!("listing Deployments: {e}"))?
        .items
        .into_iter()
        .map(
            |deployment| match deployment.labels().get("l8s.io/host").cloned() {
                Some(host) => (
                    format!("Lemonade on {host}"),
                    deployment,
                    format!("{lemonade},l8s.io/host={host}"),
                ),
                None => ("Lemonade".to_owned(), deployment, lemonade.clone()),
            },
        )
        .collect();
    parts.sort_by(|a, b| a.0.cmp(&b.0));
    if parts.is_empty() {
        ready = false;
        rows.push([
            "Lemonade".to_owned(),
            "no".to_owned(),
            format!("not installed in {namespace}; l8s install installs it"),
        ]);
    }
    let gateway = format!("{}-gateway", settings.release);
    if let Some(deployment) = deployments
        .get_opt(&gateway)
        .await
        .map_err(|e| format!("reading Deployment {gateway}: {e}"))?
    {
        parts.push((
            "Gateway".to_owned(),
            deployment,
            selector(settings, "gateway"),
        ));
    }
    for (part, deployment, pods_selector) in parts {
        let want = deployment.spec.replicas.unwrap_or(1);
        let have = deployment
            .status
            .as_ref()
            .and_then(|s| s.ready_replicas)
            .unwrap_or(0);
        let mut why = String::new();
        if have < want {
            ready = false;
            let listed = pods
                .list(&ListParams::default().labels(&pods_selector))
                .await
                .map_err(|e| format!("listing pods: {e}"))?;
            why = listed.iter().find_map(why_not_ready).unwrap_or_else(|| {
                if want == 0 {
                    "stopped while models download".to_owned()
                } else {
                    "starting".to_owned()
                }
            });
        }
        rows.push([part, format!("{have}/{want}"), why]);
    }
    let download = format!("{}-download", settings.release);
    if let Some(job) = Api::<Job>::namespaced(client, namespace)
        .get_opt(&download)
        .await
        .map_err(|e| format!("reading Job {download}: {e}"))?
    {
        let status = job.status.unwrap_or_default();
        let (state, why) = if status.succeeded.unwrap_or(0) > 0 {
            ("done".to_owned(), String::new())
        } else if status.failed.unwrap_or(0) > 0 && status.active.unwrap_or(0) == 0 {
            ready = false;
            ("failed".to_owned(), "l8s logs download says why".to_owned())
        } else {
            ready = false;
            (
                "running".to_owned(),
                "l8s logs download -f shows its progress".to_owned(),
            )
        };
        rows.push(["Download".to_owned(), state, why]);
    }
    Ok((table(&rows), ready))
}

async fn engines(client: Client, settings: &Settings) -> (String, bool) {
    let mut ready = true;
    let served: BTreeMap<String, String> =
        Api::<Model>::namespaced(client.clone(), &settings.namespace)
            .list(&ListParams::default())
            .await
            .into_iter()
            .flatten()
            .filter_map(|m| Some((m.metadata.name?, m.spec.name)))
            .collect();
    let engines: Vec<ModelDeployment> =
        Api::<ModelDeployment>::namespaced(client, &settings.namespace)
            .list(&ListParams::default())
            .await
            .into_iter()
            .flatten()
            .collect();
    if engines.is_empty() {
        return (String::new(), ready);
    }
    let mut rows = vec![["ENGINE", "MODEL", "TAGS", "READY", "WHY NOT"].map(str::to_owned)];
    for engine in engines {
        let why = condition(engine.status.as_ref(), "Ready");
        ready &= why.is_ok();
        rows.push([
            engine.metadata.name.clone().unwrap_or_default(),
            served
                .get(&engine.spec.model)
                .unwrap_or(&engine.spec.model)
                .clone(),
            if engine.spec.trusted_for.is_empty() {
                "public".to_owned()
            } else {
                engine.spec.trusted_for.join(",")
            },
            if why.is_ok() { "yes" } else { "no" }.to_owned(),
            why.err().unwrap_or_default(),
        ]);
    }
    (table(&rows), ready)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Shell {
    Sh,
    Powershell,
}

impl Shell {
    pub const fn default_for(os: Os) -> Self {
        match os {
            Os::Windows => Shell::Powershell,
            Os::Linux | Os::Other => Shell::Sh,
        }
    }

    /// A line that sets `name` to `value`.
    pub fn set(self, name: &str, value: &str) -> String {
        match self {
            Shell::Sh => format!("export {name}='{}'\n", value.replace('\'', r"'\''")),
            Shell::Powershell => {
                // PowerShell also ends a single-quoted string at U+2018 to U+201B.
                let quoted: String = value
                    .chars()
                    .flat_map(|c| {
                        let twice = c == '\'' || ('\u{2018}'..='\u{201B}').contains(&c);
                        std::iter::repeat_n(c, if twice { 2 } else { 1 })
                    })
                    .collect();
                format!("$env:{name} = '{quoted}'\n")
            }
        }
    }
}

/// The gateway's URL: the load balancer's address where the cluster gives one, else localhost,
/// where `l8s forward` serves it.
pub fn gateway_url(service: &Service, os: Os) -> String {
    let port = service
        .spec
        .as_ref()
        .and_then(|s| s.ports.as_ref())
        .and_then(|p| p.first())
        .map_or(13308, |p| p.port);
    let address = service
        .status
        .as_ref()
        .and_then(|s| s.load_balancer.as_ref())
        .and_then(|lb| lb.ingress.as_ref())
        .and_then(|i| i.first())
        .and_then(|i| i.ip.clone().or_else(|| i.hostname.clone()))
        .filter(|_| os != Os::Windows)
        .unwrap_or_else(|| "localhost".to_owned());
    match address.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => format!("https://[{v6}]:{port}/v1"),
        _ => format!("https://{address}:{port}/v1"),
    }
}

/// The certificate apps trust, the gateway's `ca.crt`, saved in l8s's directory unless
/// `dry_run`.
async fn save_ca(client: Client, settings: &Settings, dry_run: bool) -> Result<PathBuf, String> {
    let namespace = &settings.namespace;
    let gateway = format!("{}-gateway", settings.release);
    let deployment = Api::<Deployment>::namespaced(client.clone(), namespace)
        .get(&gateway)
        .await
        .map_err(|e| format!("reading Deployment {gateway}: {e}"))?;
    let secret_name = deployment
        .spec
        .template
        .spec
        .iter()
        .flat_map(|p| p.volumes.iter().flatten())
        .find(|v| v.name == "tls")
        .and_then(|v| v.secret.as_ref()?.secret_name.clone())
        .ok_or_else(|| format!("{gateway} mounts no tls Secret"))?;
    let secret = Api::<Secret>::namespaced(client, namespace)
        .get(&secret_name)
        .await
        .map_err(|e| format!("reading the gateway's certificate from Secret {secret_name}: {e}; ask your admin for it, and pass it with --ca"))?;
    let ca = secret
        .data
        .as_ref()
        .and_then(|d| d.get("ca.crt"))
        .ok_or_else(|| format!("Secret {secret_name} has no ca.crt"))?;
    let path = settings
        .dirs
        .config
        .join(format!("ca-{namespace}-{}.pem", settings.release));
    if dry_run {
        eprintln!("l8s: would save the certificate in {}", path.display());
        return Ok(path);
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::write(&path, &ca.0).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// Lines that set what apps read: the gateway's URL, the key, and the certificate to trust.
pub async fn env(
    settings: &Settings,
    shell: Shell,
    key_file: Option<PathBuf>,
    dry_run: bool,
) -> Result<String, String> {
    let url = if let Some(url) = &settings.gateway_url {
        url.clone()
    } else {
        let service =
            Api::<Service>::namespaced(settings.client(false).await?, &settings.namespace)
                .get(&settings.release)
                .await
                .map_err(|e| format!("reading Service {}: {e}", settings.release))?;
        gateway_url(&service, Os::this())
    };
    let ca = match &settings.ca {
        Some(ca) => ca.clone(),
        None => save_ca(settings.client(false).await?, settings, dry_run).await?,
    };
    let key = match key_file {
        Some(path) => Some(
            fs::read_to_string(&path)
                .map_err(|e| format!("{}: {e}", path.display()))?
                .trim()
                .to_owned(),
        ),
        None => std::env::var("L8S_KEY").ok().filter(|k| !k.is_empty()),
    };
    let ca = ca.display().to_string();
    let mut out = shell.set("OPENAI_BASE_URL", &url);
    match key {
        Some(key) => out.push_str(&shell.set("OPENAI_API_KEY", &key)),
        None => eprintln!("l8s: no key: pass --key-file, or set L8S_KEY, for OPENAI_API_KEY"),
    }
    out.push_str(&shell.set("L8S_CA", &ca));
    out.push_str(&shell.set("NODE_EXTRA_CA_CERTS", &ca));
    if url.contains("://localhost:") {
        eprintln!("l8s: apps reach the gateway at localhost while l8s forward runs");
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Part {
    Lemonade,
    Gateway,
    Download,
}

/// The name of the pod whose log `l8s logs` prints, from the component's pods and the optional host.
///
/// With several hosts each runs its own Lemonade, its pods labelled `l8s.io/host`; one without the
/// label is the chart's single Lemonade. The newest pod of the chosen host wins, so a restart shows
/// the new pod's log.
fn pick_pod(
    pods: &[Pod],
    part: Part,
    host: Option<&str>,
    namespace: &str,
) -> Result<String, String> {
    if host.is_some() && part != Part::Lemonade {
        return Err("--host applies to the lemonade log only; the gateway and the model download run once per install".to_owned());
    }
    let host_of = |pod: &Pod| pod.labels().get("l8s.io/host").cloned();
    let mut hosts: Vec<String> = pods.iter().filter_map(host_of).collect();
    hosts.sort();
    hosts.dedup();
    if let Some(wanted) = host {
        let mine: Vec<&Pod> = pods
            .iter()
            .filter(|p| host_of(p).as_deref() == Some(wanted))
            .collect();
        return newest(&mine).ok_or_else(|| {
            if hosts.is_empty() {
                format!("no Lemonade runs on {wanted}: this install runs Lemonade on one host only")
            } else {
                format!(
                    "no Lemonade runs on {wanted}: Lemonade runs on {}",
                    hosts.join(" and ")
                )
            }
        });
    }
    if hosts.len() > 1 {
        return Err(format!(
            "Lemonade runs on {}; pass --host",
            hosts.join(" and ")
        ));
    }
    let all: Vec<&Pod> = pods.iter().collect();
    newest(&all).ok_or_else(|| {
        let name = match part {
            Part::Lemonade => "lemonade",
            Part::Gateway => "gateway",
            Part::Download => "download",
        };
        format!("no {name} pod in {namespace}")
    })
}

fn newest(pods: &[&Pod]) -> Option<String> {
    pods.iter()
        .max_by_key(|p| p.metadata.creation_timestamp.clone())
        .and_then(|p| p.metadata.name.clone())
}

pub async fn logs(
    client: Client,
    settings: &Settings,
    part: Part,
    follow: bool,
    tail: Option<i64>,
    host: Option<String>,
) -> Result<(), String> {
    let (component, container) = match part {
        Part::Lemonade => ("lemonade", "lemonade"),
        Part::Gateway => ("gateway", "gateway"),
        Part::Download => ("download", "download"),
    };
    let pods: Api<Pod> = Api::namespaced(client, &settings.namespace);
    let listed = pods
        .list(&ListParams::default().labels(&selector(settings, component)))
        .await
        .map_err(|e| format!("listing pods: {e}"))?
        .items;
    let pod = pick_pod(&listed, part, host.as_deref(), &settings.namespace)?;
    let params = LogParams {
        container: Some(container.to_owned()),
        follow,
        tail_lines: tail,
        ..LogParams::default()
    };
    let mut lines = pods
        .log_stream(&pod, &params)
        .await
        .map_err(|e| format!("reading {pod}'s log: {e}"))?
        .lines();
    while let Some(line) = lines.try_next().await.map_err(|e| e.to_string())? {
        println!("{line}");
    }
    Ok(())
}

/// Serves the gateway on localhost's `port`, through the API server, until interrupted.
pub async fn forward(client: Client, settings: &Settings, port: u16) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("listening on localhost:{port}: {e}"))?;
    eprintln!("l8s: forwarding https://localhost:{port} to the gateway; Ctrl-C stops");
    let pods: Api<Pod> = Api::namespaced(client, &settings.namespace);
    let selector = selector(settings, "gateway");
    loop {
        let (mut connection, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let pods = pods.clone();
        let selector = selector.clone();
        tokio::spawn(async move {
            let forwarded = async {
                let listed = pods
                    .list(
                        &ListParams::default()
                            .labels(&selector)
                            .fields("status.phase=Running"),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                let pod = listed
                    .items
                    .first()
                    .and_then(|p| p.metadata.name.clone())
                    .ok_or("the gateway isn't running")?;
                let mut forwarder = pods
                    .portforward(&pod, &[13308])
                    .await
                    .map_err(|e| e.to_string())?;
                let mut upstream = forwarder.take_stream(13308).ok_or("no stream")?;
                tokio::io::copy_bidirectional(&mut connection, &mut upstream)
                    .await
                    .map_err(|e| e.to_string())?;
                drop(upstream);
                forwarder.join().await.map_err(|e| e.to_string())
            };
            if let Err(e) = forwarded.await {
                eprintln!("l8s: forwarding a connection: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(json: serde_json::Value) -> Service {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn apps_reach_the_load_balancer_or_else_localhost() {
        let balanced = service(serde_json::json!({
            "metadata": {"name": "lemonade"},
            "spec": {"type": "LoadBalancer", "ports": [{"name": "https", "port": 13308}]},
            "status": {"loadBalancer": {"ingress": [{"ip": "192.0.2.10", "ipMode": "VIP"}]}}
        }));
        assert_eq!(
            gateway_url(&balanced, Os::Linux),
            "https://192.0.2.10:13308/v1"
        );
        assert_eq!(
            gateway_url(&balanced, Os::Windows),
            "https://localhost:13308/v1"
        );
        let pending = service(serde_json::json!({
            "metadata": {"name": "lemonade"},
            "spec": {"type": "ClusterIP", "ports": [{"port": 13310}]},
            "status": {"loadBalancer": {}}
        }));
        assert_eq!(
            gateway_url(&pending, Os::Linux),
            "https://localhost:13310/v1"
        );
        let ipv6 = service(serde_json::json!({
            "metadata": {"name": "lemonade"},
            "spec": {"type": "LoadBalancer", "ports": [{"port": 13308}]},
            "status": {"loadBalancer": {"ingress": [{"ip": "2001:db8::10"}]}}
        }));
        assert_eq!(
            gateway_url(&ipv6, Os::Linux),
            "https://[2001:db8::10]:13308/v1"
        );
        let named = service(serde_json::json!({
            "metadata": {"name": "lemonade"},
            "spec": {"type": "LoadBalancer", "ports": [{"port": 13308}]},
            "status": {"loadBalancer": {"ingress": [{"hostname": "ai.example.com"}]}}
        }));
        assert_eq!(
            gateway_url(&named, Os::Linux),
            "https://ai.example.com:13308/v1"
        );
    }

    #[test]
    fn each_shell_gets_its_own_quoting() {
        assert_eq!(Shell::Sh.set("A", "it's"), "export A='it'\\''s'\n");
        assert_eq!(Shell::Powershell.set("A", "it's"), "$env:A = 'it''s'\n");
        assert_eq!(
            Shell::Powershell.set("A", "it\u{2019}s; rm"),
            "$env:A = 'it\u{2019}\u{2019}s; rm'\n"
        );
    }

    #[test]
    fn a_pending_pod_says_why_it_isnt_scheduled() {
        let pod: Pod = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "lemonade-0"},
            "status": {"phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/1 nodes are available: 1 Insufficient amd.com/gpu."
            }]}
        }))
        .unwrap();
        assert_eq!(
            why_not_ready(&pod).unwrap(),
            "not scheduled: 0/1 nodes are available: 1 Insufficient amd.com/gpu."
        );
        let crashing: Pod = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "lemonade-0"},
            "status": {"phase": "Running", "containerStatuses": [{
                "name": "lemonade", "ready": false, "restartCount": 3, "image": "i", "imageID": "",
                "state": {"waiting": {"reason": "CrashLoopBackOff", "message": "back-off 40s"}},
                "lastState": {"terminated": {"exitCode": 137, "reason": "OOMKilled"}}
            }]}
        }))
        .unwrap();
        assert_eq!(
            why_not_ready(&crashing).unwrap(),
            "lemonade CrashLoopBackOff, last ended OOMKilled: back-off 40s"
        );
    }

    fn lemonade_pod(name: &str, host: Option<&str>, created: &str) -> Pod {
        let labels = host.map(|h| serde_json::json!({"l8s.io/host": h}));
        serde_json::from_value(serde_json::json!({
            "metadata": {"name": name, "creationTimestamp": created, "labels": labels}
        }))
        .unwrap()
    }

    #[test]
    fn one_lemonade_without_the_host_label_is_chosen_as_before() {
        let pods = [
            lemonade_pod("old", None, "2026-01-01T00:00:00Z"),
            lemonade_pod("new", None, "2026-01-02T00:00:00Z"),
        ];
        assert_eq!(pick_pod(&pods, Part::Lemonade, None, "l").unwrap(), "new");
    }

    #[test]
    fn several_hosts_need_the_flag_and_it_picks_the_hosts_pod() {
        let pods = [
            lemonade_pod("a", Some("agent-0"), "2026-01-01T00:00:00Z"),
            lemonade_pod("b", Some("agent-1"), "2026-01-02T00:00:00Z"),
        ];
        assert_eq!(
            pick_pod(&pods, Part::Lemonade, None, "l").unwrap_err(),
            "Lemonade runs on agent-0 and agent-1; pass --host"
        );
        assert_eq!(
            pick_pod(&pods, Part::Lemonade, Some("agent-0"), "l").unwrap(),
            "a"
        );
    }

    #[test]
    fn a_host_with_no_pod_names_the_hosts_that_run_lemonade() {
        let pods = [
            lemonade_pod("a", Some("agent-0"), "2026-01-01T00:00:00Z"),
            lemonade_pod("b", Some("agent-1"), "2026-01-02T00:00:00Z"),
        ];
        assert_eq!(
            pick_pod(&pods, Part::Lemonade, Some("agent-2"), "l").unwrap_err(),
            "no Lemonade runs on agent-2: Lemonade runs on agent-0 and agent-1"
        );
        let single = [lemonade_pod("a", None, "2026-01-01T00:00:00Z")];
        assert_eq!(
            pick_pod(&single, Part::Lemonade, Some("agent-2"), "l").unwrap_err(),
            "no Lemonade runs on agent-2: this install runs Lemonade on one host only"
        );
    }

    #[test]
    fn a_hosts_newest_pod_wins_after_a_restart() {
        let pods = [
            lemonade_pod("a-old", Some("agent-0"), "2026-01-01T00:00:00Z"),
            lemonade_pod("a-new", Some("agent-0"), "2026-01-03T00:00:00Z"),
            lemonade_pod("b", Some("agent-1"), "2026-01-04T00:00:00Z"),
        ];
        assert_eq!(
            pick_pod(&pods, Part::Lemonade, Some("agent-0"), "l").unwrap(),
            "a-new"
        );
    }

    #[test]
    fn the_host_flag_is_refused_for_the_gateway_and_the_download() {
        let pods = [lemonade_pod("g", None, "2026-01-01T00:00:00Z")];
        for part in [Part::Gateway, Part::Download] {
            assert!(
                pick_pod(&pods, part, Some("agent-0"), "l")
                    .unwrap_err()
                    .starts_with("--host applies to the lemonade log only")
            );
        }
        assert_eq!(
            pick_pod(&[], Part::Gateway, None, "l").unwrap_err(),
            "no gateway pod in l"
        );
    }
}
