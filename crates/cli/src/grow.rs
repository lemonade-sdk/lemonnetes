//! Hosts for a release: host kinds made from the hardware joined hosts report, their Nodes labeled,
//! and the upgrade that serves on them. On a release that runs on one host, that switches it to
//! several first, in two upgrades, the first running zot on the server, the second adding the
//! hosts, the server one of them, so its Lemonade serves until its own host's takes over.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use k8s_openapi::api::core::v1::{Node, Secret};
use kube::Api;
use kube::api::ListParams;
use serde_json::{Map, Value, json};

use crate::config::Settings;
use crate::hardware::{Report, one_family};
use crate::install::render_gid;
use crate::install::{Options, Removals, SeveralHosts, helm_output, upgrade_with};
use crate::join::{own_network, registry_of};
use crate::kinds::joined;
use crate::live::gpu_memory_mib;
use crate::node::TAG;
use crate::plan::{Input, Kube, Plan, Step};
use crate::registry::{CA_CERT, REGISTRIES, certificate};

/// Secret zot serves with, as several-hosts.md step 6 makes it.
pub const REGISTRY_TLS: &str = "l8s-registry-tls";
/// The label that makes a Node a host of a kind.
pub const HOST_KIND: &str = "node-restriction.kubernetes.io/l8s-host-kind";

/// What serving on hosts needs that the values given don't say.
#[derive(Debug)]
pub struct Grow {
    /// The K3s server's Node, where the gateway, zot, and the download Job run.
    pub server: String,
    /// The host kind the server takes, so its own Lemonade still serves.
    pub kind: String,
    /// The release runs on one host, so this switches it to several, in two upgrades.
    pub switch: bool,
    /// Each Node to label a host, and its kind: joined hosts no kind labels yet, and when
    /// switching, the server.
    pub labels: Vec<(String, String)>,
    /// When switching, the tags of the engines the server served alone, which it's labeled for, so
    /// it serves them still.
    pub server_tags: Vec<String>,
    /// Each Node's UID as l8s found it, by name, so a Node made again since takes no label.
    pub uids: BTreeMap<String, String>,
    /// The host kinds l8s makes, of joined hosts' reports, and when switching with values that
    /// give none, the server's, which the last upgrade takes.
    pub hosts: Option<Value>,
    /// The server's kind runs on `ROCm`, whose build Job needs the GPU the one-host Lemonade holds.
    pub rocm: bool,
    /// The values l8s sets ahead of yours: `node`, zot on it, and the registry's address and
    /// clients where this host's registries.yaml names it.
    pub values: Value,
    /// Of your values, those the first upgrade takes: `node`, `zot`, and `registry`.
    pub first: Value,
    /// Where the cluster lacks Secret `REGISTRY_TLS`, the step that makes it as the plan runs, from
    /// the CA l8s install keeps here.
    pub tls: Option<Kube>,
    /// What the last upgrade removes of the release's models and engines, as your values drop them.
    pub removals: Removals,
}

/// Merges `over` into `base` as Helm merges values files: maps key by key, anything else replaced.
fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                merge(base.entry(key).or_insert(Value::Null), value);
            }
        }
        (base, over) => *base = over,
    }
}

/// The values `files` set, merged in order.
pub fn values_of(files: &[PathBuf]) -> Result<Value, String> {
    let mut values = Value::Object(Map::new());
    for file in files {
        let text = fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
        let given: Value =
            serde_saphyr::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
        if !given.is_null() {
            merge(&mut values, given);
        }
    }
    Ok(values)
}

fn has_hosts(values: &Value) -> bool {
    values
        .get("hostKinds")
        .and_then(Value::as_object)
        .is_some_and(|kinds| !kinds.is_empty())
}

/// The registry's host, of `registry`, a `host:port`.
fn host_of(registry: &str) -> &str {
    registry.rsplit_once(':').map_or(registry, |(host, _)| host)
}

/// Every value the release has, its chart's defaults among them.
pub fn all_values(settings: &Settings) -> Result<Value, String> {
    serde_json::from_str(&helm_output(
        settings,
        &[
            "get",
            "values",
            &settings.release,
            "--all",
            "--output",
            "json",
        ],
    )?)
    .map_err(|e| e.to_string())
}

/// The tags of the engines `given` values give, else the release's, `current`.
fn engine_tags(current: &Value, given: &Value) -> Vec<String> {
    let tags: BTreeSet<String> = given
        .get("engines")
        .or_else(|| current.get("engines"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|engine| engine.get("tags").and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    tags.into_iter().collect()
}

/// Whether the release runs as several hosts: its values give `hostKinds`.
pub fn runs_on_hosts(settings: &Settings) -> Result<bool, String> {
    Ok(has_hosts(&all_values(settings)?))
}

/// Whether hosts are in play, so l8s looks for them, which reads Nodes and kube-system: `several`
/// asks for them, or `given` values, or the release's, `current`, give `hostKinds`. An upgrade of a
/// release on one host reads only its namespace, as a namespace admin may.
fn in_play(several: SeveralHosts, given: &Value, current: &Value) -> bool {
    several != SeveralHosts::No || has_hosts(given) || has_hosts(current)
}

/// Whether hosts are in play for `options` on the release `settings` name, as `in_play` says.
pub fn hosts_in_play(options: &Options, settings: &Settings) -> Result<bool, String> {
    Ok(in_play(
        options.several_hosts,
        &values_of(&options.values)?,
        &all_values(settings)?,
    ))
}

/// What serving on hosts needs, if anything: hosts that joined with no kind yet, values that give
/// a one-host release hosts, or `--several-hosts` on one.
pub async fn grow(options: &Options, settings: &Settings) -> Result<Option<Grow>, String> {
    let given = values_of(&options.values)?;
    let current = all_values(settings)?;
    let client = settings.client(false).await?;
    let server = server_of(client.clone(), &given, &current).await?;
    let mut kinds = current
        .get("hostKinds")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let named = given
        .get("hostKinds")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    kinds.extend(named.clone());
    let nodes = Api::<Node>::all(client.clone())
        .list(&ListParams::default())
        .await
        .map_err(|e| format!("listing Nodes: {e}"))?
        .items;
    let joined = joined(
        &nodes,
        &server,
        &kinds,
        &crate::node::admitted(client.clone()).await?,
    )?;
    if let Some(note) = crate::node::unadmitted_note(&joined.unadmitted) {
        eprintln!("l8s: {note}");
    }
    let switch = !has_hosts(&current);
    if !switch && joined.labels.is_empty()
        || switch
            && joined.labels.is_empty()
            && named.is_empty()
            && options.several_hosts == SeveralHosts::No
    {
        return Ok(None);
    }
    let mut added = joined.kinds;
    let mut labels = joined.labels;
    let (kind, server_tags) = if switch {
        let kind = server_kind(options, &named, &current, &given, &added)?;
        if let Some((name, value)) = kind.1 {
            added.insert(name, value);
        }
        labels.insert(0, (server.clone(), kind.0.clone()));
        (kind.0, engine_tags(&current, &given))
    } else {
        (String::new(), Vec::new())
    };
    kinds.extend(added.clone());
    let backend = kinds
        .get(&kind)
        .and_then(|kind| kind.get("backend"))
        .or_else(|| given.get("backend"))
        .or_else(|| current.get("backend"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let clients = given
        .pointer("/registry/clients")
        .or_else(|| current.pointer("/registry/clients"))
        .filter(|clients| {
            clients
                .as_array()
                .is_some_and(|clients| !clients.is_empty())
        });
    // With --no-k3s, the cluster isn't this host's K3s, so its registries.yaml, if any, isn't the cluster's.
    let here = (!options.no_k3s)
        .then(|| crate::registry::read_root(REGISTRIES))
        .transpose()?
        .flatten();
    let (values, registries) = server_values(&server, clients, here.as_deref())?;
    let first: Map<String, Value> = ["node", "zot", "registry"]
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), given.get(key)?.clone())))
        .collect();
    let tls = if switch {
        registry_tls(client, settings, &given, registries).await?
    } else {
        None
    };
    Ok(Some(Grow {
        server,
        kind,
        switch,
        labels,
        server_tags,
        uids: nodes
            .iter()
            .filter_map(|node| Some((node.metadata.name.clone()?, node.metadata.uid.clone()?)))
            .collect(),
        hosts: (!added.is_empty()).then(|| json!({"hostKinds": added})),
        rocm: backend == "rocm",
        values: Value::Object(values),
        first: Value::Object(first),
        tls,
        removals: Removals::dropped(&current, &given),
    }))
}

/// The values l8s sets ahead of yours for `server`: `node`, zot pinned to it by name, and the
/// registry's address and clients, and zot's port, where `registries`, this host's registries.yaml,
/// names it, which it returns too; `clients`, as values already give them, else the network of the
/// registry's address here.
fn server_values(
    server: &str,
    clients: Option<&Value>,
    registries: Option<&str>,
) -> Result<(Map<String, Value>, Option<String>), String> {
    let pin = json!({"nodeAffinity": {"requiredDuringSchedulingIgnoredDuringExecution": {"nodeSelectorTerms": [{"matchFields": [{"key": "metadata.name", "operator": "In", "values": [server]}]}]}}});
    let mut values = Map::new();
    values.insert("node".to_owned(), json!(server));
    let mut zot = Map::new();
    zot.insert("enabled".to_owned(), json!(true));
    zot.insert("affinity".to_owned(), pin);
    let registries = registries.map(registry_of).transpose()?;
    if let Some(registry) = &registries {
        values.insert("registry".to_owned(), registry_values(registry, clients)?);
        // Hosts that joined pull from the port registries.yaml names, an earlier release's default among them.
        if let Some(port) = registry
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse::<u16>().ok())
        {
            zot.insert("service".to_owned(), json!({"nodePort": port}));
        }
    }
    values.insert("zot".to_owned(), Value::Object(zot));
    Ok((values, registries))
}

/// Values for the registry at `registry`: its address, and `clients`, or where values give none,
/// the network of the registry's address on this host, which needs it to be an IPv4 address here.
fn registry_values(registry: &str, clients: Option<&Value>) -> Result<Value, String> {
    let clients = match clients {
        Some(clients) => clients.clone(),
        None => json!([own_network(host_of(registry))?]),
    };
    Ok(json!({"address": registry, "clients": clients}))
}

/// The kind the server takes as it switches to several hosts: `--server-kind`, or the one kind
/// the values `named`, else one of its hardware, the same as one of `added` if one is, else made
/// from its one-host values, `current` and `given`, which it returns too.
fn server_kind(
    options: &Options,
    named: &Map<String, Value>,
    current: &Value,
    given: &Value,
    added: &Map<String, Value>,
) -> Result<(String, Option<(String, Value)>), String> {
    if let Some(kind) = &options.server_kind {
        return if named.contains_key(kind) || added.contains_key(kind) {
            Ok((kind.clone(), None))
        } else {
            Err(format!(
                "--server-kind is {kind}, which no host kind is: {}",
                named
                    .keys()
                    .chain(added.keys())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        };
    }
    if named.len() == 1 {
        return Ok((named.keys().next().cloned().unwrap_or_default(), None));
    }
    let made = kind_of(current, given, Path::new("/sys"), !options.no_k3s)?;
    let Some((name, value)) = made.as_object().and_then(|made| made.iter().next()) else {
        return Err("no host kind for the server".to_owned());
    };
    if let Some((same, _)) = added.iter().find(|(_, other)| *other == value) {
        return Ok((same.clone(), None));
    }
    let mut label = name.clone();
    let mut n = 2;
    while named.contains_key(&label) || added.contains_key(&label) {
        label = format!("{name}-{n}");
        n += 1;
    }
    Ok((label.clone(), Some((label, value.clone()))))
}

/// The step that makes Secret `REGISTRY_TLS`, where the cluster lacks it, for the registry `given`
/// values or this host's `registries` name.
async fn registry_tls(
    client: kube::Client,
    settings: &Settings,
    given: &Value,
    registries: Option<String>,
) -> Result<Option<Kube>, String> {
    let secrets: Api<Secret> = Api::namespaced(client, &settings.namespace);
    let tls = if secrets
        .get_opt(REGISTRY_TLS)
        .await
        .map_err(|e| format!("reading Secret {REGISTRY_TLS}: {e}"))?
        .is_some()
    {
        None
    } else {
        let registry = given
            .pointer("/registry/address")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(registries)
            .ok_or_else(|| format!("Secret {REGISTRY_TLS} isn't in {} and this host has no {REGISTRIES}: on the K3s server, run l8s install first, which sets up the registry, or create the Secret as several-hosts.md step 6 says", settings.namespace))?;
        Some(Kube::RegistryTls {
            config: settings.dirs.config.clone(),
            host: host_of(&registry).to_owned(),
            namespace: settings.namespace.clone(),
        })
    };
    Ok(tls)
}

/// The one host kind a one-host install with `current`, all its values, and `given` serves as: its
/// backend, its devices, their groups, and its GPU memory, named for its backend, or on `ROCm`, for
/// the family of this host's GPU under `sysfs`, which a `ROCm` build holds, with this host's render
/// group and GPU memory where values give none. The chart's default backend, `auto`, which a kind
/// can't name, is the one this host reports, as `l8s join` makes it, when the install is `here`.
fn kind_of(current: &Value, given: &Value, sysfs: &Path, here: bool) -> Result<Value, String> {
    let mut values = current.clone();
    merge(&mut values, given.clone());
    let backend = match values
        .get("backend")
        .and_then(Value::as_str)
        .unwrap_or("vulkan")
    {
        "auto" if here => Report::this(sysfs, None).backend,
        "auto" => {
            return Err("the release's backend is auto, which a host kind can't name, and with --no-k3s l8s can't read the server's hardware: set backend to vulkan or cpu in a values file, or switch on the K3s server".to_owned());
        }
        named => named.to_owned(),
    };
    let devices = values
        .get("devices")
        .cloned()
        .unwrap_or_else(|| json!({"amd.com/gpu": 1}));
    let gpus = devices.as_object().is_some_and(|devices| {
        devices
            .values()
            .any(|count| count.as_u64().unwrap_or(0) > 0)
    });
    // A host with no GPU, as l8s join reports one, so such hosts share the kind.
    if backend == "cpu" || !gpus {
        return Ok(json!({"cpu": {"backend": "cpu", "devices": null}}));
    }
    let mut kind = Map::new();
    kind.insert("backend".to_owned(), json!(backend));
    kind.insert("devices".to_owned(), devices);
    for key in ["deviceGroups", "gpuMemoryMiB"] {
        if let Some(value) = values.get(key).filter(|value| !value.is_null()) {
            kind.insert(key.to_owned(), value.clone());
        }
    }
    let mut name = backend.clone();
    if backend == "rocm" {
        name = one_family(sysfs)?;
        kind.insert("family".to_owned(), json!(name));
        if !kind.contains_key("deviceGroups") {
            kind.insert("deviceGroups".to_owned(), json!([render_gid()?]));
        }
        if let Some(mib) = gpu_memory_mib(sysfs).filter(|_| !kind.contains_key("gpuMemoryMiB")) {
            kind.insert("gpuMemoryMiB".to_owned(), json!(mib));
        }
    }
    Ok(json!({ name: kind }))
}

/// Secret `REGISTRY_TLS`'s manifest, with a certificate for `host` and the registry's Service in
/// `namespace`, signed by the CA in `dir`.
pub fn tls_secret(dir: &Path, host: &str, namespace: &str) -> Result<Vec<u8>, String> {
    let (cert, key) = certificate(dir, host, namespace)?;
    let ca = fs::read_to_string(dir.join(CA_CERT))
        .map_err(|e| format!("{}: {e}", dir.join(CA_CERT).display()))?;
    let secret = json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {"name": REGISTRY_TLS, "namespace": namespace},
        "stringData": {"tls.crt": cert, "tls.key": key, "ca.crt": ca},
    });
    Ok(secret.to_string().into_bytes())
}

/// The K3s server's Node: `node`, as `given` values or the release's, `current`, name it, else the
/// cluster's one control-plane Node, else its only Node.
async fn server_of(client: kube::Client, given: &Value, current: &Value) -> Result<String, String> {
    match given
        .get("node")
        .or_else(|| current.get("node"))
        .and_then(Value::as_str)
    {
        Some(node) if !node.is_empty() => Ok(node.to_owned()),
        _ => server_node(client).await,
    }
}

/// The K3s server's Node: the cluster's one control-plane Node, else its only Node.
async fn server_node(client: kube::Client) -> Result<String, String> {
    let nodes: Api<Node> = Api::all(client);
    let named = |list: Vec<Node>| -> Vec<String> {
        list.into_iter()
            .filter_map(|node| node.metadata.name)
            .collect()
    };
    let servers = named(
        nodes
            .list(&ListParams::default().labels("node-role.kubernetes.io/control-plane"))
            .await
            .map_err(|e| format!("listing Nodes: {e}"))?
            .items,
    );
    let all = named(
        nodes
            .list(&ListParams::default())
            .await
            .map_err(|e| format!("listing Nodes: {e}"))?
            .items,
    );
    match (servers.as_slice(), all.as_slice()) {
        ([server], _) | ([], [server]) => Ok(server.clone()),
        _ => Err(
            "this cluster has no one server Node: set node, in your values, to the K3s server's"
                .to_owned(),
        ),
    }
}

/// The steps that grow the release: the values l8s sets, Secret `REGISTRY_TLS` if it's needed, an
/// upgrade that runs zot on one host, once zot is ready the server labeled a host of its kind, and
/// the upgrade with your values.
pub fn plan(
    grow: &Grow,
    options: &Options,
    settings: &Settings,
    version: Option<&str>,
) -> Result<Plan, String> {
    let file = |name: &str, value: &Value, shown: String| {
        let path = settings.dirs.cache.join(name);
        let save = Step::Save {
            path: path.clone(),
            input: Input::Bytes {
                bytes: value.to_string().into_bytes(),
                shown,
            },
        };
        (save, path.display().to_string())
    };
    let (set, ours) = file(
        "grow-values.json",
        &grow.values,
        format!(
            "node {}, zot pinned to it, and the registry its registries.yaml names",
            grow.server
        ),
    );
    let (yours, first) = file(
        "grow-first-values.json",
        &grow.first,
        "node, zot, and registry, as your values set them".to_owned(),
    );
    let mut steps = vec![set];
    let mut last = vec!["-f".to_owned(), ours.clone()];
    if let Some(hosts) = &grow.hosts {
        let names: Vec<&String> = hosts
            .get("hostKinds")
            .and_then(Value::as_object)
            .map_or_else(Vec::new, |kinds| kinds.keys().collect());
        let (write, path) = file(
            "grow-hosts.json",
            hosts,
            format!(
                "hostKinds {}, of the hosts' hardware",
                names
                    .iter()
                    .map(|name| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
        steps.push(write);
        last.extend(["-f".to_owned(), path]);
    }
    if grow.switch {
        steps.push(yours);
        steps.extend(grow.tls.clone().map(Step::Kube));
        steps.extend(
            upgrade_with(
                settings,
                version,
                ["-f".to_owned(), ours, "-f".to_owned(), first],
            )?
            .0,
        );
        steps.push(Step::Kube(Kube::StatefulSetReady {
            namespace: settings.namespace.clone(),
            name: "l8s-registry".to_owned(),
        }));
    }
    let label = |node: &String, label: String, value: String| {
        Step::Kube(Kube::LabelNode {
            uid: grow.uids.get(node).cloned(),
            node: node.clone(),
            label,
            value,
        })
    };
    steps.extend(
        grow.labels
            .iter()
            .map(|(node, kind)| label(node, HOST_KIND.to_owned(), kind.clone())),
    );
    steps.extend(
        grow.server_tags
            .iter()
            .map(|tag| label(&grow.server, format!("{TAG}{tag}"), "true".to_owned())),
    );
    let mut upgrade = upgrade_with(
        settings,
        version,
        last.into_iter().chain(
            options
                .values
                .iter()
                .flat_map(|file| ["-f".to_owned(), file.display().to_string()]),
        ),
    )?
    .0;
    if grow.switch && grow.rocm {
        stop_before_helm(&mut upgrade, settings);
    }
    steps.extend(upgrade);
    Ok(Plan(steps))
}

/// Stops Lemonade for the devices a `ROCm` build takes just before `upgrade`'s Helm step, once no
/// check before it can refuse, so a refusal leaves Lemonade serving.
fn stop_before_helm(upgrade: &mut Vec<Step>, settings: &Settings) {
    if let Some(helm) = upgrade
        .iter()
        .position(|step| matches!(step, Step::HelmUpgrade(_)))
    {
        upgrade.insert(
            helm,
            Step::Kube(Kube::ScaleToZero {
                namespace: settings.namespace.clone(),
                deployment: settings.release.clone(),
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Dirs, File, Flags};
    #[cfg(unix)]
    use crate::plan::golden;

    #[cfg(unix)]
    #[test]
    fn growing_upgrades_with_the_registry_on_one_host_then_labels_the_server_then_adds_the_hosts() {
        let settings = Settings::resolve(
            Flags {
                chart: Some("oci://ghcr.io/lemonade-sdk/charts/lemonnetes".to_owned()),
                chart_version: Some("0.1.0".to_owned()),
                ..Flags::default()
            },
            File::default(),
            Dirs {
                config: PathBuf::from("/home/alice/.config/l8s"),
                cache: PathBuf::from("/home/alice/.cache/l8s"),
            },
        );
        let options = Options {
            values: vec![PathBuf::from("/home/alice/hosts.yaml")],
            ..Options::default()
        };
        let grow = Grow {
            server: "host-1".to_owned(),
            hosts: Some(json!({"hostKinds": {"w7900": {}, "gfx1151": {}}})),
            kind: "w7900".to_owned(),
            switch: true,
            labels: vec![
                ("host-1".to_owned(), "w7900".to_owned()),
                ("host-2".to_owned(), "gfx1151".to_owned()),
            ],
            server_tags: vec!["finance".to_owned()],
            uids: BTreeMap::from([("host-2".to_owned(), "uid-of-host-2".to_owned())]),
            rocm: true,
            values: json!({"node": "host-1"}),
            first: json!({}),
            tls: Some(Kube::RegistryTls {
                config: PathBuf::from("/home/alice/.config/l8s"),
                host: "server.example.lan".to_owned(),
                namespace: "lemonade".to_owned(),
            }),
            removals: Removals::default(),
        };
        let planned = plan(&grow, &options, &settings, None).unwrap();
        golden("install-grow", &planned);
        // Lemonade stops for the ROCm build's devices only once nothing before Helm can refuse.
        // The last upgrade's, after the registry's on one host.
        let at = |wanted: fn(&Step) -> bool| planned.0.iter().rposition(wanted).unwrap();
        let stop = at(|s| matches!(s, Step::Kube(Kube::ScaleToZero { .. })));
        assert!(at(|s| matches!(s, Step::Fits(_))) < stop, "{planned}");
        assert!(at(|s| matches!(s, Step::Release(_))) < stop, "{planned}");
        assert_eq!(
            stop + 1,
            at(|s| matches!(s, Step::HelmUpgrade(_))),
            "{planned}"
        );
    }

    #[test]
    fn a_host_serving_alone_becomes_a_kind_of_its_backend_devices_groups_gpu_memory_and_rocm_family()
     {
        let current = json!({"backend": "vulkan", "deviceGroups": [992], "gpuMemoryMiB": 64042});
        assert_eq!(
            kind_of(&current, &json!({}), Path::new("/absent"), true).unwrap(),
            json!({"vulkan": {"backend": "vulkan", "devices": {"amd.com/gpu": 1}, "deviceGroups": [992], "gpuMemoryMiB": 64042}})
        );
        let cpu = json!({"backend": "cpu", "devices": {"amd.com/gpu": 0}, "deviceGroups": null});
        assert_eq!(
            kind_of(&cpu, &json!({}), Path::new("/absent"), true).unwrap(),
            json!({"cpu": {"backend": "cpu", "devices": null}})
        );
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let rocm = json!({"backend": "rocm", "deviceGroups": [992]});
        assert_eq!(
            kind_of(&rocm, &json!({}), &fixtures.join("sysfs-strix-halo"), true).unwrap(),
            json!({"gfx1151": {"backend": "rocm", "family": "gfx1151", "devices": {"amd.com/gpu": 1}, "deviceGroups": [992], "gpuMemoryMiB": 64042}})
        );
        assert!(
            kind_of(&rocm, &json!({}), &fixtures.join("sysfs-cpu"), true)
                .unwrap_err()
                .contains("no GPU")
        );
    }

    #[test]
    fn a_host_on_the_chart_s_default_backend_takes_the_backend_it_reports() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let auto = json!({"backend": "auto", "deviceGroups": [992]});
        let halo = kind_of(&auto, &json!({}), &fixtures.join("sysfs-strix-halo"), true).unwrap();
        assert_eq!(halo["vulkan"]["backend"], "vulkan", "{halo}");
        let cpu = kind_of(&auto, &json!({}), &fixtures.join("sysfs-cpu"), true).unwrap();
        assert_eq!(cpu, json!({"cpu": {"backend": "cpu", "devices": null}}));
        let refused =
            kind_of(&auto, &json!({}), &fixtures.join("sysfs-strix-halo"), false).unwrap_err();
        assert!(
            refused.contains("set backend to vulkan or cpu"),
            "{refused}"
        );
    }

    /// On every OS, the grow writes its files itself, running no install(1), which Windows lacks and
    /// macOS's BSD install takes otherwise.
    #[test]
    fn growing_writes_its_files_with_no_command() {
        let settings = Settings::resolve(
            Flags {
                chart: Some("oci://ghcr.io/lemonade-sdk/charts/lemonnetes".to_owned()),
                chart_version: Some("0.1.0".to_owned()),
                ..Flags::default()
            },
            File::default(),
            Dirs {
                config: PathBuf::from("config"),
                cache: PathBuf::from("cache"),
            },
        );
        let grow = Grow {
            server: "host-1".to_owned(),
            hosts: Some(json!({"hostKinds": {"cpu": {}}})),
            kind: "cpu".to_owned(),
            switch: true,
            labels: vec![("host-1".to_owned(), "cpu".to_owned())],
            server_tags: Vec::new(),
            uids: BTreeMap::new(),
            rocm: false,
            values: json!({}),
            first: json!({}),
            tls: None,
            removals: Removals::default(),
        };
        let plan = plan(&grow, &Options::default(), &settings, None).unwrap();
        let saved = plan
            .0
            .iter()
            .filter(|step| matches!(step, Step::Save { .. }))
            .count();
        assert_eq!(saved, 3, "{plan}");
        assert!(
            plan.0
                .iter()
                .all(|step| !matches!(step, Step::Run(run) if run.argv.first().is_some_and(|program| program == "install"))),
            "{plan}"
        );
    }

    #[test]
    fn the_server_stays_trusted_for_the_tags_of_the_engines_it_served_alone() {
        let current = json!({"engines": [
            {"name": "public", "tags": []},
            {"name": "finance", "tags": ["finance"]},
            {"name": "both", "tags": ["legal", "finance"]},
            {"name": "untagged"},
        ]});
        assert_eq!(engine_tags(&current, &json!({})), ["finance", "legal"]);
        let given = json!({"engines": [{"name": "legal", "tags": ["legal"]}]});
        assert_eq!(engine_tags(&current, &given), ["legal"]);
        assert_eq!(engine_tags(&json!({}), &json!({})), Vec::<String>::new());
    }

    #[test]
    fn the_registry_s_secret_is_signed_as_the_plan_runs_so_the_plan_holds_no_key() {
        let dir = std::env::temp_dir().join(format!("l8s-grow-tls-{}", std::process::id()));
        crate::registry::make_ca(&dir).unwrap();
        let step = Kube::RegistryTls {
            config: dir.clone(),
            host: "server.example.lan".to_owned(),
            namespace: "lemonade".to_owned(),
        };
        assert!(!format!("{step:?} {step}").contains("PRIVATE KEY"));
        let secret: Value =
            serde_json::from_slice(&tls_secret(&dir, "server.example.lan", "lemonade").unwrap())
                .unwrap();
        assert_eq!(
            secret["metadata"],
            json!({"name": REGISTRY_TLS, "namespace": "lemonade"})
        );
        for key in ["tls.crt", "tls.key", "ca.crt"] {
            assert!(
                secret["stringData"][key]
                    .as_str()
                    .unwrap()
                    .starts_with("-----BEGIN"),
                "{key}"
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_one_host_upgrade_with_values_alone_looks_for_no_hosts() {
        let one = json!({"backend": "vulkan", "hostKinds": {}});
        let values = json!({"settings": {"ctx_size": 8192}});
        assert!(!in_play(SeveralHosts::No, &values, &one));
        assert!(in_play(SeveralHosts::Yes, &values, &one));
        assert!(in_play(
            SeveralHosts::No,
            &json!({"hostKinds": {"cpu": {}}}),
            &one
        ));
        assert!(in_play(
            SeveralHosts::No,
            &values,
            &json!({"hostKinds": {"cpu": {}}})
        ));
    }

    #[test]
    fn the_registry_comes_from_this_host_s_registries_yaml_only_when_there_is_one_to_read() {
        let given = json!(["192.0.2.0/24"]);
        let (values, registry) = server_values("host-1", Some(&given), None).unwrap();
        assert_eq!(registry, None);
        assert!(!values.contains_key("registry"), "{values:?}");
        let text = crate::registry::registries_yaml("server.example.lan:30050");
        let (values, registry) = server_values("host-1", Some(&given), Some(&text)).unwrap();
        assert_eq!(registry.as_deref(), Some("server.example.lan:30050"));
        assert_eq!(
            values.get("registry"),
            Some(&json!({"address": "server.example.lan:30050", "clients": ["192.0.2.0/24"]}))
        );
    }

    #[test]
    fn zot_listens_on_the_port_this_host_s_registries_yaml_names_so_older_hosts_keep_pulling() {
        let given = json!(["192.0.2.0/24"]);
        let text = crate::registry::registries_yaml("server.example.lan:30500");
        let (values, _) = server_values("host-1", Some(&given), Some(&text)).unwrap();
        assert_eq!(values["zot"]["service"], json!({"nodePort": 30500}));
        let (values, _) = server_values("host-1", Some(&given), None).unwrap();
        assert_eq!(values["zot"].get("service"), None, "{values:?}");
    }

    #[test]
    fn the_registry_s_clients_come_from_values_before_its_address_s_network() {
        let given = json!(["192.0.2.0/24"]);
        assert_eq!(
            registry_values("server.example.lan:30050", Some(&given)).unwrap(),
            json!({"address": "server.example.lan:30050", "clients": ["192.0.2.0/24"]})
        );
        let refused = registry_values("server.example.lan:30050", None).unwrap_err();
        assert!(refused.contains("set registry.clients"), "{refused}");
    }

    #[test]
    fn values_files_merge_as_helm_merges_them() {
        let dir = std::env::temp_dir().join(format!("l8s-grow-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.yaml"), dir.join("b.yaml"));
        fs::write(
            &a,
            "node: server\nzot: {enabled: true, pvc: {storage: 10Gi}}\nengines: [a]\n",
        )
        .unwrap();
        fs::write(
            &b,
            "zot: {pvc: {storage: 20Gi}}\nengines: [b]\nhostKinds: {gpu: {}}\n",
        )
        .unwrap();
        let values = values_of(&[a, b]).unwrap();
        assert_eq!(
            values,
            json!({"node": "server", "zot": {"enabled": true, "pvc": {"storage": "20Gi"}}, "engines": ["b"], "hostKinds": {"gpu": {}}})
        );
        assert!(has_hosts(&values));
        assert!(!has_hosts(&json!({"hostKinds": {}})));
        fs::remove_dir_all(&dir).unwrap();
    }
}
