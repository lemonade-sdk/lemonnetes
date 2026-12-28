//! This host's AMD GPUs, and amdgpu's process isolation, which l8s sets with a udev rule.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use k8s_openapi::api::core::v1::{Node, Pod};
use kube::api::ListParams;
use kube::{Api, Client};

use crate::config::Settings;
use crate::host::k3s::root_file;
use crate::plan::{Input, Run, Step};

/// The udev rule that keeps amdgpu's `enforce_isolation` at 1 on each GPU, from the moment it binds.
pub const GPU_ISOLATION_RULE: &str = "/etc/udev/rules.d/90-l8s-gpu-isolation.rules";
/// Why `--no-gpu-isolation` is refused where l8s installs no K3s on this host.
pub const NOT_HERE: &str = "--no-gpu-isolation sets up amdgpu on the Linux host l8s installs K3s on, and this install runs none";
/// The rule's file, which l8s install and join write there, and which l8s removes only as it wrote it:
/// amdgpu takes one value per partition of a GPU, so the rule writes back what the GPU reports with
/// each value 1.
pub const GPU_ISOLATION_UDEV: &str = "# l8s install or l8s join wrote this file, and l8s uninstall removes it.\nACTION==\"add|bind\", SUBSYSTEM==\"pci\", DRIVER==\"amdgpu\", TEST==\"enforce_isolation\", TEST==\"run_cleaner_shader\", PROGRAM==\"/usr/bin/sed s/[0-3]/1/g /sys%p/enforce_isolation\", ATTR{enforce_isolation}=\"%c\"\n";
/// The rule an earlier l8s wrote there, without the cleaner shader's test, which is l8s's too.
pub const GPU_ISOLATION_UDEV_EARLIER: &str = "# l8s install or l8s join wrote this file, and l8s uninstall removes it.\nACTION==\"add|bind\", SUBSYSTEM==\"pci\", DRIVER==\"amdgpu\", TEST==\"enforce_isolation\", PROGRAM==\"/usr/bin/sed s/[0-3]/1/g /sys%p/enforce_isolation\", ATTR{enforce_isolation}=\"%c\"\n";
/// Whether amdgpu runs one GPU process at a time on each of this host's GPUs that can, and clears
/// the GPU's local memory between them, which `ROCm` leaves for any process running beside it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GpuIsolation {
    #[default]
    On,
    Off,
}

impl GpuIsolation {
    /// The steps that turn it on for each of `gpus` that can isolate, writing the udev rule that
    /// sets each to 1 as it binds, unless a file l8s didn't write holds its place (`rule`), and 1
    /// now; or off, where the rule l8s wrote is here, 0 now, then the rule removed, which marks the
    /// reset unfinished until each write succeeds. A GPU whose setting can't be read stops the
    /// reset, keeping the rule for a later run.
    pub fn steps(self, gpus: &[AmdGpu], rule: GpuRule) -> Result<Vec<Step>, String> {
        let write = |value: &'static str, partitions: usize, gpu: &AmdGpu| {
            let text = vec![value; partitions].join(" ");
            let mut run = Run::root(["tee".to_owned(), gpu.isolation().display().to_string()]);
            run.stdin = Some(Input::Bytes {
                bytes: format!("{text}\n").into_bytes(),
                shown: text,
            });
            Step::Run(run)
        };
        match self {
            GpuIsolation::On => {
                let able: Vec<Step> = gpus
                    .iter()
                    .filter_map(|gpu| match gpu.partitions {
                        Some(Ok(partitions)) if gpu.cleaner => Some(write("1", partitions, gpu)),
                        _ => None,
                    })
                    .collect();
                if able.is_empty() && rule != GpuRule::Ours {
                    return Ok(Vec::new());
                }
                Ok((rule != GpuRule::Foreign)
                    .then(|| {
                        root_file(
                            GPU_ISOLATION_RULE,
                            "0644",
                            GPU_ISOLATION_UDEV,
                            "a udev rule that sets amdgpu's enforce_isolation to 1, on each of a GPU's partitions, as it binds",
                        )
                    })
                    .into_iter()
                    .chain(able)
                    .collect())
            }
            GpuIsolation::Off if rule == GpuRule::Ours => {
                let mut steps = Vec::new();
                for gpu in gpus {
                    match &gpu.partitions {
                        Some(Ok(partitions)) => steps.push(write("0", *partitions, gpu)),
                        Some(Err(e)) => {
                            return Err(format!(
                                "{}: {e}, so l8s keeps {GPU_ISOLATION_RULE} until it can set it to 0",
                                gpu.isolation().display()
                            ));
                        }
                        None => {}
                    }
                }
                steps.push(Step::Run(Run::root(["rm", "-f", GPU_ISOLATION_RULE])));
                Ok(steps)
            }
            GpuIsolation::Off => Ok(Vec::new()),
        }
    }
}

/// What holds l8s's udev rule's place under a host's root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GpuRule {
    #[default]
    Absent,
    /// The rule l8s writes, as it wrote it, which l8s may remove.
    Ours,
    /// A file l8s didn't write, or can't read, which l8s leaves as it is.
    Foreign,
}

impl GpuRule {
    pub fn at(root: &Path) -> Self {
        let path = root.join(GPU_ISOLATION_RULE.trim_start_matches('/'));
        // l8s writes no symlink, so one is an admin's, even one to nothing or to l8s's text.
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return GpuRule::Absent,
            Ok(entry) if entry.is_file() => {}
            _ => return GpuRule::Foreign,
        }
        match fs::read_to_string(&path) {
            Ok(text) if text == GPU_ISOLATION_UDEV || text == GPU_ISOLATION_UDEV_EARLIER => {
                GpuRule::Ours
            }
            _ => GpuRule::Foreign,
        }
    }
}

/// What l8s says of `gpus` that can't isolate, if any.
pub fn gpu_isolation_note(gpus: &[AmdGpu]) -> Option<String> {
    let unable: Vec<String> = gpus
        .iter()
        .filter(|gpu| !matches!(gpu.partitions, Some(Ok(_))) || !gpu.cleaner)
        .map(|gpu| gpu.device.display().to_string())
        .collect();
    (!unable.is_empty()).then(|| format!(
        "amdgpu offers no enforce_isolation, or no cleaner shader, on {}, so GPU processes there run at once, and a Lemonade given a GPU won't start engines of more than one label on this host: update the kernel and the GPU's firmware",
        unable.join(", ")
    ))
}

/// An amdgpu GPU under sysfs, by its DRM card's device directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmdGpu {
    pub device: PathBuf,
    /// How many partitions its `enforce_isolation` sets, one value each, if it has one, or why it
    /// can't be read.
    pub partitions: Option<Result<usize, String>>,
    /// amdgpu runs its cleaner shader here, as it lists `run_cleaner_shader`: without it,
    /// `enforce_isolation` limits no GPU to one process and clears nothing.
    pub cleaner: bool,
}

impl AmdGpu {
    pub fn isolation(&self) -> PathBuf {
        self.device.join("enforce_isolation")
    }

    /// Each DRM card under `sysfs` that amdgpu drives, as Lemonade's pod checks them.
    pub fn all(sysfs: &Path) -> Vec<Self> {
        let mut gpus: Vec<Self> = fs::read_dir(sysfs.join("class/drm"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|card| card.path().join("device"))
            .filter(|device| {
                fs::read_link(device.join("driver"))
                    .is_ok_and(|driver| driver.file_name().is_some_and(|name| name == "amdgpu"))
            })
            .map(|device| {
                let isolation = device.join("enforce_isolation");
                Self {
                    partitions: isolation.exists().then(|| {
                        fs::read_to_string(&isolation)
                            .map(|values| values.split_whitespace().count().max(1))
                            .map_err(|e| e.to_string())
                    }),
                    cleaner: device.join("run_cleaner_shader").exists(),
                    device,
                }
            })
            .collect();
        gpus.sort_by(|a, b| a.device.cmp(&b.device));
        gpus
    }
}

/// The Node of this host among `nodes`, by the hostname K3s annotates its Node with, if one alone
/// has it.
pub fn local_node(nodes: &[Node], hostname: &str) -> Option<String> {
    let mut matching = nodes.iter().filter(|node| {
        node.metadata
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.get("k3s.io/hostname"))
            .is_some_and(|name| name == hostname)
    });
    match (matching.next(), matching.next()) {
        (Some(node), None) => node.metadata.name.clone(),
        _ => None,
    }
}

/// The pods among `pods` that still run, by namespace and name.
pub fn running(pods: &[Pod]) -> Vec<String> {
    pods.iter()
        .filter(|pod| {
            !pod.status
                .as_ref()
                .and_then(|status| status.phase.as_deref())
                .is_some_and(|phase| phase == "Succeeded" || phase == "Failed")
        })
        .map(|pod| {
            format!(
                "{}/{}",
                pod.metadata.namespace.as_deref().unwrap_or_default(),
                pod.metadata.name.as_deref().unwrap_or_default()
            )
        })
        .collect()
}

/// What `left_steps` reads of a host: its name, as K3s annotates its Node with it, its sysfs, and
/// what holds the place of the udev rule l8s writes.
#[derive(Debug, Clone)]
pub struct Here {
    pub hostname: String,
    pub sysfs: PathBuf,
    pub rule: GpuRule,
}

impl Here {
    pub fn this() -> Result<Self, String> {
        Ok(Self {
            hostname: fs::read_to_string("/proc/sys/kernel/hostname")
                .map_err(|e| format!("this host's name: {e}"))?
                .trim()
                .to_owned(),
            sysfs: PathBuf::from("/sys"),
            rule: GpuRule::at(Path::new("/")),
        })
    }
}

/// The Lemonade pods, of any release, that run on the Node of host `hostname`, by namespace and
/// name; or, as the error, why l8s can't tell: which Node is this host's, or what runs there.
pub async fn lemonades_here(client: &Client, hostname: &str) -> Result<Vec<String>, String> {
    let cant = |e: String| format!("l8s can't tell whether a Lemonade pod runs here: {e}");
    let nodes = Api::<Node>::all(client.clone())
        .list(&ListParams::default())
        .await
        .map_err(|e| cant(format!("listing Nodes: {e}")))?;
    let node = local_node(&nodes.items, hostname)
        .ok_or_else(|| cant("no one Node of the cluster's is this host's".to_owned()))?;
    let pods = Api::<Pod>::all(client.clone())
        .list(
            &ListParams::default()
                .labels("app.kubernetes.io/name=l8s,app.kubernetes.io/component=lemonade")
                .fields(&format!("spec.nodeName={node}")),
        )
        .await
        .map_err(|e| cant(format!("listing the pods on Node {node}: {e}")))?;
    Ok(running(&pods.items))
}

/// `no_lemonade_here` on the K3s here, through `kubeconfig`, a copy of its own, which this deletes.
pub async fn no_lemonade_in_k3s_here(settings: &Settings, kubeconfig: &Path) -> Result<(), String> {
    let client = Settings {
        kubeconfig: Some(kubeconfig.to_owned()),
        context: None,
        ..settings.clone()
    }
    .client(false)
    .await;
    let checked = match client {
        Ok(client) => no_lemonade_here(&client, &Here::this()?.hostname).await,
        Err(e) => Err(format!(
            "--no-gpu-isolation leaves GPU isolation on, since l8s can't reach the K3s here: {e}"
        )),
    };
    let _ = fs::remove_file(kubeconfig);
    checked
}

/// Refuses `--no-gpu-isolation` on a host where K3s runs while a Lemonade pod, of any release, runs
/// on its Node, or l8s can't tell: Lemonade checks isolation only as it starts, so it would serve on
/// without it.
pub async fn no_lemonade_here(client: &Client, hostname: &str) -> Result<(), String> {
    let lemonades = lemonades_here(client, hostname)
        .await
        .map_err(|e| format!("--no-gpu-isolation leaves GPU isolation on, since {e}"))?;
    if !lemonades.is_empty() {
        return Err(format!(
            "--no-gpu-isolation would leave {} serving without GPU isolation until it restarts: remove it first, as l8s uninstall --keep-k3s does, then run l8s install --no-gpu-isolation",
            lemonades.join(", ")
        ));
    }
    Ok(())
}

/// After an uninstall that keeps K3s, the steps that turn `here`'s GPU isolation off, if l8s turned
/// it on; or why it stays: a Lemonade pod, of any release, still runs on its Node, or the cluster
/// can't say which Node is this host's, or what runs there.
pub async fn left_steps(client: &Client, here: &Here) -> Result<Vec<Step>, String> {
    if here.rule != GpuRule::Ours {
        return Ok(Vec::new());
    }
    let lemonades = lemonades_here(client, &here.hostname).await?;
    if !lemonades.is_empty() {
        return Err(format!(
            "{} on this host still run with it",
            lemonades.join(", ")
        ));
    }
    GpuIsolation::Off.steps(&AmdGpu::all(&here.sysfs), GpuRule::Ours)
}

/// Runs this host's `left_steps`, or says why it keeps its GPU isolation.
pub async fn isolation_left(client: &Client) -> Result<(), String> {
    match left_steps(client, &Here::this()?).await {
        Ok(steps) => {
            for step in steps {
                if let Step::Run(run) = step {
                    run.run(None)?;
                }
            }
        }
        Err(why) => eprintln!("l8s: kept GPU isolation and {GPU_ISOLATION_RULE}: {why}"),
    }
    Ok(())
}
