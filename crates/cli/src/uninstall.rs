//! `l8s uninstall`: on a cluster l8s didn't install, or with K3s kept, the release and what it
//! leaves in the cluster; where l8s installed K3s's server on this host, or joined it to a cluster
//! as K3s's agent, K3s, with all it stored, and the files l8s wrote here, with the kernel's
//! settings as they were before. Each step finds its work done, or does it, so a run that stopped
//! partway finishes when run again.

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::fmt::Debug;
use std::io::IsTerminal;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use k8s_openapi::NamespaceResourceScope;
use k8s_openapi::api::admissionregistration::v1::{
    ValidatingAdmissionPolicy, ValidatingAdmissionPolicyBinding,
};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{
    ConfigMap, Namespace, Node, PersistentVolumeClaim, Pod, Secret, ServiceAccount,
};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use k8s_openapi::api::rbac::v1::{Role, RoleBinding};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kube::api::{
    ApiResource, DeleteParams, DynamicObject, GroupVersionKind, ListParams, Patch, PatchParams,
};
use kube::core::discovery::v2::APIGroupDiscovery;
use kube::{Api, Client, Resource};
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::config::{File, K3sOrigin, Settings};
use crate::install::{
    AmdGpu, GATEWAY_ARCHIVE, GpuIsolation, GpuRule, K3S_ADMISSION, K3S_AUDIT_POLICY, K3S_CURL_HOME,
    K3S_PROXY_ENV, KERNEL_BEFORE, KUBELET_SYSCTLS_FILE, NO_PANIC_REBOOT, NO_PANIC_REBOOT_UNIT, Os,
    RANCHER_DESKTOP_CONTEXT, helm, kubelet_runs,
};
use crate::join::{K3S_PORTS, K3S_RANGES, TIMESYNCD, TOKEN_FILE};
use crate::plan::{Kube, Plan, Run, Step};
use crate::registry::{
    Owned, REGISTRIES, REGISTRIES_BACKUP, REGISTRIES_OWNED, Unmerged, read_root, unmerged,
    unmerged_steps,
};

const K3S_UNINSTALL: &str = "/usr/local/bin/k3s-uninstall.sh";
const K3S_AGENT_UNINSTALL: &str = "/usr/local/bin/k3s-agent-uninstall.sh";
/// K3s's node password, which its uninstall scripts keep, so an agent can join again while its Node
/// and the password's hash stay on the server; a server's hash goes with its datastore.
const K3S_NODE_PASSWORD: &str = "/etc/rancher/node/password";
/// The registry's CA, which l8s install makes in its config directory for the hosts that join.
const REGISTRY_CA_FILES: [&str; 2] = ["registry-ca.key", "registry-ca.crt"];
/// The label the several-hosts playbook puts on the server's Node, so K3s's load balancer keeps
/// the gateway there.
const SERVICE_LB: &str = "svccontroller.k3s.cattle.io/enablelb";
const CONTROL_PLANE: &str = "node-role.kubernetes.io/control-plane";
/// The group of Lemonnetes's custom resources: its Users, Sessions, Models, Tools, and engines.
const GROUP: &str = "l8s.lemonade-server.ai";
/// The hooks the release leaves, and the objects they use, by the components the chart labels them
/// with: the download, the GPU builds, the stop and start Jobs, with hosts, the registry's status,
/// and helm test's last pod and its `NetworkPolicy`.
const HOOK_COMPONENTS: &str = "download,scale,registry-status,test";
/// The Secrets l8s install, or you, make beside the release, which every release in the namespace
/// shares.
const SHARED_SECRETS: [&str; 2] = ["l8s-registry-tls", "l8s-proxy"];
/// The namespace of the sandboxes' controller, which the tools playbook installs, not l8s.
const AGENT_SANDBOX: &str = "agent-sandbox-system";
const POLL: Duration = Duration::from_secs(2);
const PODS_END: Duration = Duration::from_mins(5);

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub remove_models: bool,
    pub keep_k3s: KeepK3s,
    /// Remove the K3s server `l8s install` found running here too.
    pub remove_k3s: bool,
    pub force_agents: bool,
    pub keys: Keys,
}

/// What happens to the K3s l8s set up here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum KeepK3s {
    /// Removed, with all it stored.
    #[default]
    No,
    /// Kept, without l8s's entries in registries.yaml from its next start.
    Yes,
    /// Kept, and restarted, so it reads registries.yaml without l8s's entries now.
    Restarted,
}

/// What happens to the Users and keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Keys {
    #[default]
    Keep,
    /// Removed once you say yes, on a terminal.
    Remove,
    /// Removed without asking, as `--yes` says.
    RemoveUnasked,
}

/// What K3s l8s set up on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum K3s {
    /// None: Lemonnetes runs on a cluster the kubeconfig reaches, which l8s didn't install here.
    Elsewhere,
    /// K3s's server, which l8s install, or the several-hosts playbook, installed here, as the
    /// kubeconfig, l8s's copy of K3s's, says; `present` while its uninstall script is here.
    Server { present: bool },
    /// K3s's agent, which l8s join joined to a server's cluster, as its token shows; `present`
    /// while its uninstall script is here.
    Agent { present: bool },
    /// Neither K3s, though files only l8s install or join write are here, as after one stopped
    /// before K3s started.
    Left,
}

/// What `l8s uninstall` finds on this host.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each says whether a file l8s writes is on the host"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThisHost {
    pub os: Os,
    pub k3s: K3s,
    /// `l8s install` found K3s's server running here, as config.json records.
    pub adopted: bool,
    /// The unit from `--no-panic-reboot` is here.
    pub panic_unit: bool,
    /// What holds the place of the udev rule l8s install or join writes to keep amdgpu's
    /// `enforce_isolation` at 1: only the rule as l8s wrote it is l8s's to remove.
    pub gpu_isolation_rule: GpuRule,
    /// This host's amdgpu GPUs.
    pub gpus: Vec<AmdGpu>,
    /// The time server l8s join set for timesyncd.
    pub timesyncd: bool,
    /// The registry's CA, in l8s's config directory.
    pub registry_ca: bool,
    /// systemd runs this host, rather than `OpenRC`, as K3s's install script supports both.
    pub systemd: bool,
    /// The gateway's image archive l8s install --image-archive put where K3s imports it, or
    /// perhaps there, where l8s may not look.
    pub gateway_archive: bool,
    /// registries.yaml without l8s's entries, where `REGISTRIES_OWNED` records them, or why it
    /// can't be read, which matters only where l8s edits the file.
    pub registries: Result<Option<Unmerged>, String>,
}

impl ThisHost {
    /// What's on the host whose root directory is `root`, with `kubeconfig_env`, `KUBECONFIG`. Only
    /// files l8s alone writes show that l8s set K3s up: K3s's hardening guide has everyone write
    /// the kubelet's kernel settings.
    pub fn this(settings: &Settings, kubeconfig_env: Option<&OsStr>, root: &Path) -> Self {
        let os = Os::this();
        let [server, agent, token, before, panic_unit, timesyncd] = [
            K3S_UNINSTALL,
            K3S_AGENT_UNINSTALL,
            TOKEN_FILE,
            KERNEL_BEFORE,
            NO_PANIC_REBOOT_UNIT,
            TIMESYNCD,
        ]
        .map(|path| os == Os::Linux && root.join(path.trim_start_matches('/')).exists());
        let gpu_isolation_rule = if os == Os::Linux {
            GpuRule::at(root)
        } else {
            GpuRule::Absent
        };
        // l8s install records its kubeconfig in config.json; the several-hosts playbook, without
        // it, has KUBECONFIG name l8s's copy of K3s's. A context, as l8s install --no-k3s records,
        // names another cluster, as install's own check takes it.
        let copy = settings.dirs.config.join("kubeconfig");
        let ours = os == Os::Linux
            && settings.context.is_none()
            && settings
                .kubeconfig
                .as_deref()
                .or_else(|| kubeconfig_env.map(Path::new))
                == Some(copy.as_path());
        // Nothing names a cluster, yet K3s's server and l8s's record of the kernel's settings are
        // here: a first l8s install that stopped after starting K3s, before saving config.json.
        let unsaved = os == Os::Linux
            && settings.kubeconfig.is_none()
            && settings.context.is_none()
            && kubeconfig_env.is_none();
        // Join's token first: config.json can outlast a server l8s uninstalled on a host since
        // joined to another.
        let k3s = if token || (agent && (before || panic_unit)) {
            K3s::Agent { present: agent }
        } else if ours || (unsaved && server && before) {
            K3s::Server { present: server }
        } else if (before
            || panic_unit
            || (gpu_isolation_rule == GpuRule::Ours && settings.context.is_none()))
            && !server
            && !agent
        {
            K3s::Left
        } else {
            K3s::Elsewhere
        };
        let [text, owned, backup] = [REGISTRIES, REGISTRIES_OWNED, REGISTRIES_BACKUP].map(|path| {
            if os == Os::Linux {
                read_root(
                    &root
                        .join(path.trim_start_matches('/'))
                        .display()
                        .to_string(),
                )
            } else {
                Ok(None)
            }
        });
        let registries = owned.and_then(|owned| match owned {
            Some(owned) => {
                let owned: Owned =
                    serde_json::from_str(&owned).map_err(|e| format!("{REGISTRIES_OWNED}: {e}"))?;
                Ok(Some(unmerged(
                    text?.as_deref(),
                    &owned,
                    backup?.as_deref(),
                )?))
            }
            None => Ok(None),
        });
        Self {
            os,
            k3s,
            adopted: settings.file.k3s == Some(K3sOrigin::Adopted),
            panic_unit,
            gpu_isolation_rule,
            gpus: if gpu_isolation_rule == GpuRule::Ours {
                AmdGpu::all(&root.join("sys"))
            } else {
                Vec::new()
            },
            timesyncd,
            registry_ca: settings.dirs.config.join(REGISTRY_CA_FILES[0]).exists(),
            systemd: root.join("run/systemd/system").exists(),
            // K3s keeps its agent directory for root alone, so one l8s can't look in may hold it:
            // its removal through sudo does nothing if it isn't there.
            gateway_archive: os == Os::Linux
                && root
                    .join(GATEWAY_ARCHIVE.trim_start_matches('/'))
                    .try_exists()
                    .unwrap_or(true),
            registries,
        }
    }

    /// The command that restarts K3s's service here, by the host's init system.
    fn restart(&self) -> [&'static str; 3] {
        let service = if let K3s::Agent { .. } = self.k3s {
            "k3s-agent"
        } else {
            "k3s"
        };
        if self.systemd {
            ["systemctl", "restart", service]
        } else {
            ["rc-service", service, "restart"]
        }
    }

    /// Whether the plan for `keep_k3s` edits registries.yaml: where K3s stays, or once it's gone;
    /// not where K3s's uninstall removes the file with the rest.
    fn edits_registries(&self, keep_k3s: KeepK3s) -> bool {
        match self.k3s {
            K3s::Elsewhere => false,
            K3s::Server { present: true } | K3s::Agent { present: true } => keep_k3s != KeepK3s::No,
            K3s::Server { present: false } | K3s::Agent { present: false } | K3s::Left => {
                keep_k3s == KeepK3s::No
            }
        }
    }

    /// Whether l8s uninstall removes the release through the cluster's API: on a cluster l8s
    /// didn't install, or on K3s's server that `keep_k3s` keeps; elsewhere, K3s's uninstall
    /// deletes all it stored, the release with it.
    fn has_release(&self, keep_k3s: KeepK3s) -> bool {
        match self.k3s {
            K3s::Elsewhere => true,
            K3s::Server { present } => present && keep_k3s != KeepK3s::No,
            K3s::Agent { .. } | K3s::Left => false,
        }
    }
}

/// The plan for `options` on `here`: on a cluster l8s didn't install, or with K3s kept, the release
/// and its leftovers; then, to remove K3s's server or agent, K3s, or with it gone, the files l8s
/// install or join wrote for it, and the kernel's settings as they were.
pub fn plan(here: &ThisHost, options: Options, settings: &Settings) -> Result<Plan, String> {
    let mut steps = if here.has_release(options.keep_k3s) {
        release_steps(here, options, settings)
    } else {
        Vec::new()
    };
    let present = matches!(
        here.k3s,
        K3s::Server { present: true } | K3s::Agent { present: true }
    );
    let unmerged = here.registries.as_ref().ok().and_then(Option::as_ref);
    let archive = Step::Run(Run::root(["rm", "-f", GATEWAY_ARCHIVE]));
    if options.keep_k3s != KeepK3s::No {
        if here.gateway_archive && here.k3s == (K3s::Server { present: true }) {
            steps.push(archive.clone());
        }
        if let (true, Some(registries)) = (present, unmerged) {
            steps.extend(unmerged_steps(registries));
        }
        // Whatever changed, as a run after one whose restart failed changes nothing.
        if present && options.keep_k3s == KeepK3s::Restarted {
            steps.push(Step::Run(Run::root(here.restart())));
        }
        // The K3s server here stays, and other releases' pods on it may still want its GPUs isolated.
        if here.k3s == (K3s::Server { present: true }) && here.gpu_isolation_rule == GpuRule::Ours {
            steps.push(Step::GpuIsolationLeft);
        }
        return Ok(Plan(steps));
    }
    let (k3s, joined) = match here.k3s {
        K3s::Elsewhere => return Ok(Plan(steps)),
        K3s::Server { present: true } => (Run::root([K3S_UNINSTALL]), false),
        K3s::Server { present: false } => (
            Run::root([
                "rm",
                "-f",
                K3S_PROXY_ENV,
                K3S_AUDIT_POLICY,
                K3S_ADMISSION,
                K3S_NODE_PASSWORD,
            ]),
            false,
        ),
        K3s::Agent { present: true } => (Run::root([K3S_AGENT_UNINSTALL]), true),
        K3s::Agent { present: false } => (Run::root(["rm", "-f", TOKEN_FILE, K3S_PROXY_ENV]), true),
        // An install or join that stopped before K3s started: the server's files too, as an
        // install writes them before K3s's installer runs.
        K3s::Left => (
            Run::root([
                "rm",
                "-f",
                TOKEN_FILE,
                K3S_PROXY_ENV,
                K3S_AUDIT_POLICY,
                K3S_ADMISSION,
            ]),
            true,
        ),
    };
    steps.push(Step::Run(k3s));
    // K3s's own uninstall deletes it with the rest of /etc/rancher/k3s.
    if !present {
        steps.push(Step::Run(Run::root(["rm", "-rf", K3S_CURL_HOME])));
    }
    if here.k3s == (K3s::Server { present: true }) {
        steps.push(Step::Run(Run::root(["rm", "-f", K3S_NODE_PASSWORD])));
    }
    // K3s's own uninstall deletes its images directory with the rest.
    if here.gateway_archive && !present {
        steps.push(archive);
    }
    if let (false, Some(registries)) = (present, unmerged) {
        steps.extend(unmerged_steps(registries));
    }
    if here.panic_unit {
        steps.extend([
            Step::Run(Run::root([
                "systemctl",
                "disable",
                "--now",
                NO_PANIC_REBOOT,
            ])),
            Step::Run(Run::root(["rm", "-f", NO_PANIC_REBOOT_UNIT])),
            Step::Run(Run::root(["systemctl", "daemon-reload"])),
        ]);
    }
    // A GPU whose setting can't be read stops the uninstall, which keeps the rule, before it removes anything.
    steps.extend(GpuIsolation::Off.steps(&here.gpus, here.gpu_isolation_rule)?);
    if joined {
        steps.push(Step::JoinFirewall);
        if here.timesyncd {
            steps.extend([
                Step::Run(Run::root(["rm", "-f", TIMESYNCD])),
                Step::Run(Run::root(["systemctl", "restart", "systemd-timesyncd"])),
            ]);
        }
    }
    // Last, since its record can be the last file that shows l8s set this host up: a run that
    // stops before it finds the host's cleanup still to finish.
    steps.push(Step::Kernel);
    steps.extend(config_steps(here, settings));
    Ok(Plan(steps))
}

/// The files `l8s uninstall` removes from l8s's config directory on `here`: the registry's CA, but
/// on a joined host, and once K3s's server goes, config.json's record of it.
fn config_steps(here: &ThisHost, settings: &Settings) -> Vec<Step> {
    let mut steps = Vec::new();
    if here.registry_ca && !matches!(here.k3s, K3s::Agent { .. }) {
        steps.push(Step::Run(Run::new(
            ["rm".to_owned(), "-f".to_owned()].into_iter().chain(
                REGISTRY_CA_FILES
                    .iter()
                    .map(|file| settings.dirs.config.join(file).display().to_string()),
            ),
        )));
    }
    // With K3s gone, the record would claim a K3s someone installs here later.
    if matches!(here.k3s, K3s::Server { .. }) && settings.file.k3s.is_some() {
        steps.push(Step::Write {
            path: settings.dirs.file(),
            file: Box::new(File {
                k3s: None,
                ..settings.file.clone()
            }),
        });
    }
    steps
}

/// On a cluster l8s didn't install, or with K3s kept, the steps that uninstall the release and its
/// leftovers, as `options` says.
fn release_steps(here: &ThisHost, options: Options, settings: &Settings) -> Vec<Step> {
    let namespace = &settings.namespace;
    let release = &settings.release;
    let mut steps = Vec::new();
    steps.push(Step::Helm(helm(
        settings,
        [
            "uninstall",
            release,
            "--wait",
            "--cascade",
            "foreground",
            "--timeout",
            "10m",
            "--ignore-not-found",
        ],
        namespace,
    )));
    steps.push(Step::Kube(Kube::Leftovers {
        namespace: namespace.clone(),
        release: release.clone(),
        models: options.remove_models,
    }));
    if let K3s::Server { .. } = here.k3s {
        steps.push(Step::Kube(Kube::ServiceLb));
    }
    if options.keys != Keys::Keep {
        steps.push(Step::Kube(Kube::Keys {
            namespace: namespace.clone(),
            release: release.clone(),
        }));
        if options.remove_models && namespace != "default" && !namespace.starts_with("kube-") {
            steps.push(Step::Kube(Kube::DeleteNamespace(namespace.clone())));
        }
    }
    steps
}

impl Options {
    /// These options on `here`: a K3s server `l8s install` found running stays, as with
    /// `--keep-k3s`, unless `--remove-k3s` asks.
    pub fn on(self, here: &ThisHost) -> Self {
        let adopted = matches!(here.k3s, K3s::Server { .. }) && here.adopted;
        if adopted && self.keep_k3s == KeepK3s::No && !self.remove_k3s {
            Self {
                keep_k3s: KeepK3s::Yes,
                ..self
            }
        } else {
            self
        }
    }

    /// Uninstalls, or with `dry_run`, prints how; then says what stays.
    pub async fn run(&self, settings: &Settings, dry_run: bool) -> Result<(), String> {
        let here = ThisHost::this(
            settings,
            env::var_os("KUBECONFIG").as_deref(),
            Path::new("/"),
        );
        let options = self.on(&here);
        if here.edits_registries(options.keep_k3s) {
            here.registries.clone()?;
        }
        let plan = plan(&here, options, settings)?;
        if dry_run {
            print!("{plan}");
            return Ok(());
        }
        if options.keys == Keys::Remove
            && plan
                .0
                .iter()
                .any(|step| matches!(step, Step::Kube(Kube::Keys { .. })))
        {
            confirm(plan.0.iter().find_map(|step| match step {
                Step::Kube(Kube::DeleteNamespace(name)) => Some(name.as_str()),
                _ => None,
            }))?;
        }
        if here.k3s == (K3s::Server { present: true })
            && options.keep_k3s == KeepK3s::No
            && !options.force_agents
        {
            let nodes = async {
                Api::<Node>::all(settings.client(false).await?)
                    .list(&ListParams::default())
                    .await
                    .map_err(|e| e.to_string())
            }
            .await
            .map_err(|e| {
                format!(
                    "l8s can't reach this host's K3s to check for hosts joined to it ({e}): start it with sudo systemctl start k3s, or pass --force-agents to remove K3s anyway"
                )
            })?;
            let agents: Vec<String> = nodes
                .items
                .into_iter()
                .filter(|node| {
                    !node
                        .metadata
                        .labels
                        .as_ref()
                        .is_some_and(|labels| labels.contains_key(CONTROL_PLANE))
                })
                .filter_map(|node| node.metadata.name)
                .collect();
            if !agents.is_empty() {
                return Err(format!(
                    "hosts joined this cluster as K3s agents: {}. For each, run l8s node remove <name> here, which stops it serving, then l8s uninstall on it, then kubectl delete node <name> here; then run l8s uninstall here again. Or pass --force-agents to remove K3s here anyway, which leaves them with no server",
                    agents.join(", ")
                ));
            }
        }
        plan.run(settings).await?;
        let sandbox = if here.has_release(options.keep_k3s) {
            match Api::<Namespace>::all(settings.client(false).await?)
                .get_opt(AGENT_SANDBOX)
                .await
            {
                Ok(found) => found.is_some(),
                // A namespace's admin may not read Namespaces, so can't tell.
                Err(kube::Error::Api(status)) if status.code == 403 => false,
                Err(e) => return Err(format!("reading Namespace {AGENT_SANDBOX}: {e}")),
            }
        } else {
            false
        };
        eprintln!("{}", kept(&here, options, settings, sandbox));
        Ok(())
    }
}

/// Asks, on a terminal, before the keys of every install on the cluster go, and with them
/// `namespace`, if it's to go too.
fn confirm(namespace: Option<&str>) -> Result<(), String> {
    let also = namespace.map_or(String::new(), |name| {
        format!(", and Namespace {name}, once nothing else is in it")
    });
    let refused = format!(
        "l8s uninstall --remove-keys deletes every Lemonnetes User and key on the cluster, every install's, with the custom resource definitions{also}: type yes when asked, or pass --yes"
    );
    if !std::io::stdin().is_terminal() {
        return Err(refused);
    }
    eprint!(
        "l8s: --remove-keys deletes Lemonnetes's custom resource definitions, and with them every User and key on this cluster, every install's{also}. Type yes to go on: "
    );
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    if answer.trim() == "yes" {
        Ok(())
    } else {
        Err(refused)
    }
}

/// What `options` did on `here`, and what stays, with agent-sandbox, if `sandbox`.
pub fn kept(here: &ThisHost, options: Options, settings: &Settings, sandbox: bool) -> String {
    let namespace = &settings.namespace;
    let release = &settings.release;
    let ca = if here.registry_ca {
        "; deleted the registry's CA, and its key, from l8s's config directory"
    } else {
        ""
    };
    let restart = here.restart().join(" ");
    let service = if let K3s::Agent { .. } = here.k3s {
        "k3s-agent"
    } else {
        "k3s"
    };
    let present = matches!(
        here.k3s,
        K3s::Server { present: true } | K3s::Agent { present: true }
    );
    let registries = match (
        options.keep_k3s,
        here.registries.as_ref().ok().and_then(Option::as_ref),
    ) {
        (KeepK3s::Yes, Some(_)) if present => format!(
            "\nl8s: took its entries out of registries.yaml, with the registry's CA they name, which K3s reads as it starts: sudo {restart} applies that now."
        ),
        (KeepK3s::Restarted, Some(_)) if present => format!(
            "\nl8s: took its entries out of registries.yaml, with the registry's CA they name, and restarted {service}, which reads it."
        ),
        _ => String::new(),
    };
    match here.k3s {
        K3s::Agent { .. } | K3s::Left if options.keep_k3s != KeepK3s::No => {
            return format!(
                "l8s: --keep-k3s keeps K3s, and the files l8s wrote for it, on this host; on the cluster's server, l8s uninstall removes Lemonnetes.{registries}"
            );
        }
        K3s::Agent { present: true } => {
            return "l8s: removed K3s's agent from this host, with the files and firewall rules l8s join added. Its Node stays on the server, NotReady: kubectl delete node <name> there removes it.".to_owned();
        }
        K3s::Agent { present: false } => {
            return "l8s: K3s's agent was gone from this host already; removed the files and firewall rules l8s join left.".to_owned();
        }
        K3s::Left => {
            return format!(
                "l8s: K3s isn't on this host; removed the files and firewall rules l8s install or join left{ca}."
            );
        }
        K3s::Server { present: true } if options.keep_k3s == KeepK3s::No => {
            return format!(
                "l8s: removed K3s, and with all it stored, {release}, its models, the Users and keys, and the gateway's certificate{ca}."
            );
        }
        K3s::Server { present: false } if options.keep_k3s == KeepK3s::No => {
            return format!(
                "l8s: K3s was gone from this host already; removed the files l8s install left{ca}."
            );
        }
        K3s::Server { present: false } => {
            return "l8s: K3s is gone from this host already, so --keep-k3s keeps nothing; l8s uninstall without it removes the files l8s install left.".to_owned();
        }
        K3s::Elsewhere | K3s::Server { present: true } => {}
    }
    let mut kept = Vec::new();
    if !options.remove_models {
        kept.push(format!(
            "the models' volume, {release}-models, so a reinstall downloads nothing again (l8s uninstall --remove-models deletes it)"
        ));
    }
    if options.keys == Keys::Keep {
        kept.push(format!(
            "the Users and keys, and the gateway's certificate: a reinstall in {namespace} serves them again, so every key still open keeps working and apps keep trusting the gateway; close keys with l8s key close, or delete them all with l8s uninstall --remove-keys"
        ));
    }
    if let K3s::Server { .. } = here.k3s {
        kept.push(if here.adopted {
            "K3s, which l8s install found running here, with the files l8s wrote for it, AMD's GPU device plugin, which helm -n kube-system uninstall amd-gpu removes, and the kernel's settings its kubelet needs; l8s uninstall --remove-k3s removes them, with all K3s stored"
        } else {
            "K3s, as --keep-k3s asks, with the files l8s wrote for it, AMD's GPU device plugin, which helm -n kube-system uninstall amd-gpu removes, and the kernel's settings its kubelet needs; l8s uninstall without --keep-k3s removes them"
        }
        .to_owned());
    } else if here.os == Os::Windows && settings.context.as_deref() == Some(RANCHER_DESKTOP_CONTEXT)
    {
        kept.push(
            "Rancher Desktop and its Kubernetes, which Reset Kubernetes, on its Troubleshooting page, removes"
                .to_owned(),
        );
    } else {
        kept.push("the cluster, which l8s didn't install".to_owned());
    }
    if sandbox {
        kept.push(format!(
            "agent-sandbox, in {AGENT_SANDBOX}, which the tools playbook installs: kubectl delete -f agent-sandbox.yaml removes it"
        ));
    }
    format!(
        "l8s: uninstalled {release}.\nl8s: kept {}.{registries}",
        kept.join("; ")
    )
}

/// Sets the kernel's settings back on this host, as `kernel_restore` says.
pub fn restore_kernel() -> Result<(), String> {
    for run in kernel_restore(Path::new("/")) {
        run.run(None)?;
    }
    Ok(())
}

/// What sets the kernel's settings back, on the host whose root directory is `root`, to those
/// `KERNEL_BEFORE` recorded before l8s install or join first changed them, removing the kubelet's
/// settings file and the record; nothing, saying why, if
/// there's no record, so that file isn't l8s's, or a kubelet still runs here, which may check them.
fn kernel_restore(root: &Path) -> Vec<Run> {
    let [record, sysctls] =
        [KERNEL_BEFORE, KUBELET_SYSCTLS_FILE].map(|path| root.join(path.trim_start_matches('/')));
    if !record.exists() {
        if sysctls.exists() {
            eprintln!(
                "l8s: kept {KUBELET_SYSCTLS_FILE}, and the kernel's settings: with no {KERNEL_BEFORE}, l8s can't tell it wrote them"
            );
        }
        return Vec::new();
    }
    if let Some(kubelet) = kubelet_runs(&root.join("proc")) {
        eprintln!(
            "l8s: kept the kernel's settings, {KUBELET_SYSCTLS_FILE}, and {KERNEL_BEFORE}: {kubelet} runs here, and may check them; once it's gone, l8s uninstall sets them back"
        );
        return Vec::new();
    }
    vec![
        Run::root(["rm", "-f", KUBELET_SYSCTLS_FILE]),
        Run::root(["sysctl", "-p", KERNEL_BEFORE]),
        Run::root(["rm", "-f", KERNEL_BEFORE]),
    ]
}

/// Deletes the ufw rules l8s join added, by their comments, if ufw is here.
pub fn delete_join_firewall_rules() -> Result<(), String> {
    if !Path::new("/usr/sbin/ufw").exists() {
        return Ok(());
    }
    let status = Command::new("sudo")
        .args(["ufw", "status", "numbered"])
        .output()
        .map_err(|e| format!("sudo ufw status numbered: {e}"))?;
    if !status.status.success() {
        return Err(format!(
            "sudo ufw status numbered failed: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    // From the last, since each deletion renumbers the rules after it.
    for number in join_rules(&String::from_utf8_lossy(&status.stdout))
        .iter()
        .rev()
    {
        Run::root(["ufw", "--force", "delete", &number.to_string()]).run(None)?;
    }
    Ok(())
}

/// The numbers, in `ufw status numbered`'s `status`, of the rules whose comment is one l8s join
/// gives its rules.
fn join_rules(status: &str) -> Vec<u32> {
    let comments: Vec<&str> = K3S_RANGES
        .iter()
        .map(|(_, comment)| *comment)
        .chain(K3S_PORTS.iter().map(|(_, _, comment)| *comment))
        .collect();
    status
        .lines()
        .filter_map(|line| {
            let (number, rest) = line.trim_start().strip_prefix('[')?.split_once(']')?;
            let (_, comment) = rest.rsplit_once(" # ")?;
            comments
                .contains(&comment.trim())
                .then(|| number.trim().parse().ok())
                .flatten()
        })
        .collect()
}

/// Removes `SERVICE_LB`, as the several-hosts playbook sets it, from the server's Node.
pub async fn delete_service_lb_label(client: Client) -> Result<(), String> {
    let nodes = Api::<Node>::all(client);
    let labeled = nodes
        .list(&ListParams::default().labels(&format!("{SERVICE_LB}=true,{CONTROL_PLANE}")))
        .await
        .map_err(|e| format!("listing the Nodes labeled {SERVICE_LB}: {e}"))?;
    for node in labeled.items {
        let name = node.metadata.name.unwrap_or_default();
        nodes
            .patch(
                &name,
                &PatchParams::default(),
                &Patch::Merge(json!({"metadata": {"labels": {SERVICE_LB: null}}})),
            )
            .await
            .map_err(|e| format!("removing {SERVICE_LB} from Node {name}: {e}"))?;
    }
    Ok(())
}

/// Deletes `release`'s leftovers in `namespace`, each if it's there: the hook Jobs and the objects
/// they use; zot's volume; the policy that admits Prometheus, which you or l8s made beside the
/// release; with `models`, the models' volume; and once no Helm release is left in `namespace`,
/// `SHARED_SECRETS`.
pub async fn delete_leftovers(
    client: Client,
    namespace: &str,
    release: &str,
    models: bool,
) -> Result<(), String> {
    let hooks = ListParams::default().labels(&format!(
        "app.kubernetes.io/name=l8s,app.kubernetes.io/instance={release},app.kubernetes.io/component in ({HOOK_COMPONENTS})"
    ));
    let background = DeleteParams::background();
    delete_labeled::<Job>(&client, namespace, &hooks).await?;
    delete_labeled::<Pod>(&client, namespace, &hooks).await?;
    delete_labeled::<ConfigMap>(&client, namespace, &hooks).await?;
    delete_labeled::<NetworkPolicy>(&client, namespace, &hooks).await?;
    delete_labeled::<ServiceAccount>(&client, namespace, &hooks).await?;
    delete_labeled::<Role>(&client, namespace, &hooks).await?;
    delete_labeled::<RoleBinding>(&client, namespace, &hooks).await?;
    // Helm's --wait can return while the release's pods still end, as the hook Jobs' do once deleted, and a volume
    // stays while a pod uses it.
    let pods = Api::<Pod>::namespaced(client.clone(), namespace);
    let ours = ListParams::default().labels(&format!("app.kubernetes.io/instance={release}"));
    let ended = async {
        loop {
            match pods.list(&ours).await {
                Ok(listed) if listed.items.is_empty() => return Ok(()),
                Ok(_) => tokio::time::sleep(POLL).await,
                Err(e) => return Err(format!("listing {release}'s pods in {namespace}: {e}")),
            }
        }
    };
    tokio::time::timeout(PODS_END, ended)
        .await
        .map_err(|_| format!("{release}'s pods in {namespace} were still there after 5 min; kubectl -n {namespace} get pods says which"))??;
    let claims = Api::<PersistentVolumeClaim>::namespaced(client.clone(), namespace);
    let mut volumes = vec![format!("{release}-pvc-l8s-registry-0")];
    if models {
        volumes.push(format!("{release}-models"));
    }
    for name in &volumes {
        gone(
            claims.delete(name, &background).await.map(drop),
            "PersistentVolumeClaim",
            name,
        )?;
    }
    let secrets = Api::<Secret>::namespaced(client.clone(), namespace);
    let releases: BTreeSet<String> = secrets
        .list(&ListParams::default().labels("owner=helm"))
        .await
        .map_err(|e| format!("listing the Helm releases in {namespace}: {e}"))?
        .items
        .into_iter()
        .filter_map(|secret| secret.metadata.labels?.remove("name"))
        .collect();
    if releases.is_empty() {
        for name in SHARED_SECRETS {
            gone(
                secrets.delete(name, &background).await.map(drop),
                "Secret",
                name,
            )?;
        }
    } else {
        eprintln!(
            "l8s: kept the Secrets {} in {namespace}, for the Helm releases there: {}",
            SHARED_SECRETS.join(" and "),
            releases.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    let metrics = format!("{release}-metrics");
    gone(
        Api::<NetworkPolicy>::namespaced(client.clone(), namespace)
            .delete(&metrics, &background)
            .await
            .map(drop),
        "NetworkPolicy",
        &metrics,
    )?;
    let first = pods_first(namespace, release);
    let deleted = [
        Api::<ValidatingAdmissionPolicyBinding>::all(client.clone())
            .delete(&first, &background)
            .await
            .map(drop),
        Api::<ValidatingAdmissionPolicy>::all(client)
            .delete(&first, &background)
            .await
            .map(drop),
    ];
    for (deleted, kind) in deleted.into_iter().zip([
        "ValidatingAdmissionPolicyBinding",
        "ValidatingAdmissionPolicy",
    ]) {
        match deleted {
            // A namespace's admin, who may not delete these, had a cluster admin apply them.
            Err(kube::Error::Api(status)) if status.code == 403 => eprintln!(
                "l8s: kept {kind} {first}, which you may not delete: a cluster admin deletes it with kubectl delete {} {first}",
                kind.to_lowercase()
            ),
            deleted => gone(deleted, kind, &first)?,
        }
    }
    Ok(())
}

/// The name of the copy of the policy on Lemonade's pods, and its binding, which the chart makes
/// for `release` in `namespace` as a hook, so Helm leaves them: the chart's `l8s.clusterName`, then
/// -lemonade-pods-first.
pub fn pods_first(namespace: &str, release: &str) -> String {
    let cluster: String = format!("l8s-{namespace}-{release}")
        .chars()
        .take(63)
        .collect();
    format!("{}-lemonade-pods-first", cluster.trim_end_matches('-'))
}

/// Deletes every `K` in `namespace` that `labeled` selects, Jobs with their pods.
async fn delete_labeled<K>(
    client: &Client,
    namespace: &str,
    labeled: &ListParams,
) -> Result<(), String>
where
    K: Resource<Scope = NamespaceResourceScope> + Clone + DeserializeOwned + Debug,
    K::DynamicType: Default,
{
    Api::<K>::namespaced(client.clone(), namespace)
        .delete_collection(&DeleteParams::background(), labeled)
        .await
        .map(drop)
        .map_err(|e| {
            format!(
                "deleting the hook {}s in {namespace}: {e}",
                K::kind(&K::DynamicType::default())
            )
        })
}

/// Deletes the gateway's certificate in `namespace`: cert-manager's CA Certificate, which the chart
/// keeps through an uninstall, then the TLS and CA Secrets.
async fn delete_certificate(client: Client, namespace: &str, release: &str) -> Result<(), String> {
    let background = DeleteParams::background();
    let certificate = format!("{release}-gateway-ca");
    let certificates = Api::<DynamicObject>::namespaced_with(
        client.clone(),
        namespace,
        &ApiResource::from_gvk(&GroupVersionKind::gvk(
            "cert-manager.io",
            "v1",
            "Certificate",
        )),
    );
    // First, so cert-manager can't issue its Secret again; a 404 also means no cert-manager.
    gone(
        certificates
            .delete(&certificate, &background)
            .await
            .map(drop),
        "Certificate",
        &certificate,
    )?;
    let secrets = Api::<Secret>::namespaced(client.clone(), namespace);
    for name in [
        format!("{release}-gateway-tls"),
        format!("{release}-gateway-ca"),
    ] {
        gone(
            secrets.delete(&name, &background).await.map(drop),
            "Secret",
            &name,
        )?;
    }
    Ok(())
}

/// Deletes the gateway's certificate in `namespace`, and Lemonnetes's custom resource definitions,
/// and so every User and key on the cluster.
pub async fn delete_keys(client: Client, namespace: &str, release: &str) -> Result<(), String> {
    delete_certificate(client.clone(), namespace, release).await?;
    let background = DeleteParams::background();
    let definitions = Api::<CustomResourceDefinition>::all(client);
    let listed = definitions
        .list(&ListParams::default())
        .await
        .map_err(|e| format!("listing custom resource definitions: {e}"))?;
    for definition in listed.items.iter().filter(|d| d.spec.group == GROUP) {
        let name = definition.metadata.name.clone().unwrap_or_default();
        gone(
            definitions.delete(&name, &background).await.map(drop),
            "CustomResourceDefinition",
            &name,
        )?;
    }
    Ok(())
}

/// Deletes Namespace `name`, if it's there and holds nothing but what Kubernetes puts in each:
/// its root CA's config map and its default service account.
pub async fn delete_namespace(client: Client, name: &str) -> Result<(), String> {
    // Every kind the cluster serves in a namespace, so anything of anyone's keeps it; one that
    // can't be listed keeps it too. Aggregated discovery reads them all at once, so no group can go
    // between listing it and reading its kinds.
    let finding = |e: kube::Error| {
        format!("finding the kinds the cluster serves, to tell whether {name} is empty: {e}")
    };
    let mut groups = client
        .list_core_api_versions_aggregated()
        .await
        .map_err(finding)?
        .items;
    groups.extend(
        client
            .list_api_groups_aggregated()
            .await
            .map_err(finding)?
            .items,
    );
    let kinds = match namespaced_kinds(&groups) {
        Ok(kinds) => kinds,
        Err(why) => {
            eprintln!("l8s: kept Namespace {name}, since l8s can't tell whether it's empty: {why}");
            return Ok(());
        }
    };
    let mut left = Vec::new();
    for kind in kinds {
        let listed = match Api::<DynamicObject>::namespaced_with(client.clone(), name, &kind)
            .list(&ListParams::default())
            .await
        {
            Ok(listed) => listed,
            // Its definition went since discovery, and every object of the kind with it.
            Err(kube::Error::Api(status)) if status.code == 404 => continue,
            Err(e) => {
                return Err(format!(
                    "listing the {}s in {name}, to tell whether it's empty: {e}",
                    kind.kind
                ));
            }
        };
        left.extend(
            listed
                .items
                .into_iter()
                .filter(|object| object.metadata.deletion_timestamp.is_none())
                .filter_map(|object| object.metadata.name)
                .filter(|object| {
                    !matches!(
                        (kind.kind.as_str(), object.as_str()),
                        ("ConfigMap", "kube-root-ca.crt") | ("ServiceAccount", "default")
                    )
                })
                .map(|object| format!("{} {object}", kind.kind)),
        );
    }
    if !left.is_empty() {
        eprintln!(
            "l8s: kept Namespace {name}, which holds {}",
            left.join(", ")
        );
        return Ok(());
    }
    gone(
        Api::<Namespace>::all(client)
            .delete(name, &DeleteParams::background())
            .await
            .map(drop),
        "Namespace",
        name,
    )
}

/// The kinds `groups`, the cluster's aggregated discovery, serve in a namespace that can be listed,
/// each once, in the most preferred version that serves it; or, as the error, why they may not be
/// all of them: a group or version whose discovery isn't current, or a kind it doesn't describe.
pub fn namespaced_kinds(groups: &[APIGroupDiscovery]) -> Result<Vec<ApiResource>, String> {
    let mut kinds: Vec<ApiResource> = Vec::new();
    let mut unsure = Vec::new();
    for group in groups {
        let name = group
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.name.as_deref())
            .unwrap_or_default();
        if group.versions.is_empty() {
            unsure.push(format!("group {name:?}, which lists no version"));
        }
        for version in &group.versions {
            let Some(number) = version.version.as_deref() else {
                unsure.push(format!("a version of group {name:?} with no name"));
                continue;
            };
            let api_version = if name.is_empty() {
                number.to_owned()
            } else {
                format!("{name}/{number}")
            };
            // An aggregated API whose server is down stays in discovery as Stale, with the kinds it
            // last listed, or none.
            if version.freshness.as_deref() != Some("Current") {
                unsure.push(format!(
                    "{api_version}, whose discovery is {}",
                    version.freshness.as_deref().unwrap_or("of no freshness")
                ));
                continue;
            }
            for resource in &version.resources {
                // A parent of subresources alone has no kind to list, nor objects.
                if !resource.verbs.iter().any(|verb| verb == "list") {
                    continue;
                }
                let kind = resource
                    .response_kind
                    .as_ref()
                    .and_then(|kind| kind.kind.as_deref())
                    .filter(|kind| !kind.is_empty());
                let plural = resource
                    .resource
                    .as_deref()
                    .filter(|plural| !plural.is_empty());
                let (Some(plural), Some(kind)) = (plural, kind) else {
                    unsure.push(format!("a kind of {api_version} with no name"));
                    continue;
                };
                match resource.scope.as_deref() {
                    Some("Namespaced") => {}
                    Some("Cluster") => continue,
                    _ => {
                        unsure.push(format!("{kind} of {api_version}, of no scope"));
                        continue;
                    }
                }
                if kind == "Event" || kinds.iter().any(|k| k.group == name && k.plural == plural) {
                    continue;
                }
                kinds.push(ApiResource {
                    group: name.to_owned(),
                    version: number.to_owned(),
                    api_version: api_version.clone(),
                    kind: kind.to_owned(),
                    plural: plural.to_owned(),
                });
            }
        }
    }
    if unsure.is_empty() {
        Ok(kinds)
    } else {
        Err(unsure.join("; "))
    }
}

/// `deleted`, a deletion of `kind` `name`, as done when it was already gone.
fn gone(deleted: Result<(), kube::Error>, kind: &str, name: &str) -> Result<(), String> {
    match deleted {
        Err(kube::Error::Api(status)) if status.code == 404 => Ok(()),
        done => done.map_err(|e| format!("deleting {kind} {name}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::config::{Dirs, File, Flags};
    use crate::install::{GPU_ISOLATION_RULE, GPU_ISOLATION_UDEV};
    use crate::plan::golden;
    use serde_json::Value;

    use crate::registry::{Existing, REGISTRY_CA, registries_steps};

    /// The plan for a host whose GPU settings all read.
    fn plan(here: &ThisHost, options: Options, settings: &Settings) -> Plan {
        super::plan(here, options, settings).unwrap()
    }

    /// Settings as l8s install leaves them, with `kubeconfig` in config.json.
    fn settings(kubeconfig: Option<&str>, context: Option<&str>) -> Settings {
        Settings::resolve(
            Flags::default(),
            File {
                kubeconfig: kubeconfig.map(PathBuf::from),
                context: context.map(str::to_owned),
                ..File::default()
            },
            Dirs {
                config: PathBuf::from("/home/alice/.config/l8s"),
                cache: PathBuf::from("/home/alice/.cache/l8s"),
            },
        )
    }

    fn ours() -> Settings {
        settings(Some("/home/alice/.config/l8s/kubeconfig"), None)
    }

    /// A Linux host of `k3s`, with the optional files l8s writes, the unit `--no-panic-reboot` adds
    /// and the GPU isolation rule, if `optional`.
    fn host(k3s: K3s, optional: bool) -> ThisHost {
        ThisHost {
            os: Os::Linux,
            k3s,
            panic_unit: optional,
            gpu_isolation_rule: if optional {
                GpuRule::Ours
            } else {
                GpuRule::Absent
            },
            gpus: if optional {
                vec![AmdGpu {
                    device: PathBuf::from("/sys/class/drm/card1/device"),
                    partitions: Some(Ok(1)),
                    cleaner: true,
                }]
            } else {
                Vec::new()
            },
            timesyncd: true,
            registry_ca: true,
            adopted: false,
            registries: Ok(None),
            systemd: true,
            gateway_archive: false,
        }
    }

    const SERVER: K3s = K3s::Server { present: true };

    /// A root directory, named for `name`, holding `files`, each empty.
    fn root(name: &str, files: &[&str]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("l8s-{name}-{}", std::process::id()));
        for file in files {
            let path = root.join(file.trim_start_matches('/'));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        root
    }

    // Only Linux finds K3s.
    #[cfg(target_os = "linux")]
    #[test]
    fn only_files_l8s_alone_writes_show_that_l8s_set_k3s_up_here() {
        let elsewhere = settings(None, None);
        let other = settings(Some("/home/alice/.kube/config"), None);
        for (name, files, settings, k3s) in [
            (
                "hardened-agent",
                &[K3S_AGENT_UNINSTALL, KUBELET_SYSCTLS_FILE][..],
                &elsewhere,
                K3s::Elsewhere,
            ),
            (
                "kubeadm",
                &[KUBELET_SYSCTLS_FILE][..],
                &elsewhere,
                K3s::Elsewhere,
            ),
            (
                "joined",
                &[K3S_AGENT_UNINSTALL, TOKEN_FILE, KERNEL_BEFORE][..],
                &elsewhere,
                K3s::Agent { present: true },
            ),
            (
                "failed-join",
                &[TOKEN_FILE, KERNEL_BEFORE][..],
                &elsewhere,
                K3s::Agent { present: false },
            ),
            (
                "failed-install",
                &[KERNEL_BEFORE][..],
                &elsewhere,
                K3s::Left,
            ),
            (
                "unit-left",
                &[NO_PANIC_REBOOT_UNIT][..],
                &elsewhere,
                K3s::Left,
            ),
            (
                "server",
                &[K3S_UNINSTALL, KERNEL_BEFORE, KUBELET_SYSCTLS_FILE][..],
                &ours(),
                SERVER,
            ),
            (
                "server-gone",
                &[KERNEL_BEFORE][..],
                &ours(),
                K3s::Server { present: false },
            ),
            // A server l8s uninstalled, its config.json left, then joined to another cluster.
            (
                "joined-after-a-server",
                &[K3S_AGENT_UNINSTALL, TOKEN_FILE, KERNEL_BEFORE][..],
                &ours(),
                K3s::Agent { present: true },
            ),
            (
                "server-other-cluster",
                &[K3S_UNINSTALL, KERNEL_BEFORE][..],
                &other,
                K3s::Elsewhere,
            ),
            // A first install that stopped after starting K3s, before it saved config.json.
            (
                "server-unsaved",
                &[K3S_UNINSTALL, KERNEL_BEFORE][..],
                &elsewhere,
                SERVER,
            ),
        ] {
            let root = root(name, files);
            let here = ThisHost::this(settings, None, &root);
            fs::remove_dir_all(&root).unwrap();
            assert_eq!(here.k3s, k3s, "{name}");
            assert_eq!(
                here.panic_unit,
                files.contains(&NO_PANIC_REBOOT_UNIT),
                "{name}"
            );
            assert!(!here.timesyncd, "{name}");
        }
    }

    // The several-hosts playbook's server without l8s install: K3s's kubeconfig copied to l8s's,
    // and named by KUBECONFIG, as the playbook exports it, not in config.json.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_server_the_playbook_set_up_is_found_by_kubeconfig_naming_l8s_s_copy() {
        let root = root("playbook-server", &[K3S_UNINSTALL, KUBELET_SYSCTLS_FILE]);
        let found =
            |env: &str| ThisHost::this(&settings(None, None), Some(OsStr::new(env)), &root).k3s;
        let playbook = found("/home/alice/.config/l8s/kubeconfig");
        // l8s install --no-k3s records a context, even at l8s's own kubeconfig's path.
        let no_k3s = ThisHost::this(
            &settings(Some("/home/alice/.config/l8s/kubeconfig"), Some("work")),
            None,
            &root,
        )
        .k3s;
        let other = found("/home/alice/.kube/config");
        let several = found("/home/alice/.config/l8s/kubeconfig:/home/alice/.kube/config");
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(playbook, SERVER);
        assert_eq!(other, K3s::Elsewhere);
        assert_eq!(several, K3s::Elsewhere);
        assert_eq!(no_k3s, K3s::Elsewhere);
    }

    // Only Linux finds K3s.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_k3s_l8s_install_found_running_stays_unless_remove_k3s_asks() {
        let root = root("origin", &[K3S_UNINSTALL, KERNEL_BEFORE]);
        let removes = |origin: Option<K3sOrigin>, remove_k3s: bool| {
            let mut settings = ours();
            settings.file.k3s = origin;
            let here = ThisHost::this(&settings, None, &root);
            let options = Options {
                remove_k3s,
                ..Options::default()
            }
            .on(&here);
            let planned = plan(&here, options, &settings);
            let said = kept(&here, options, &settings, false);
            let forgotten = planned.0.contains(&Step::Write {
                path: settings.dirs.file(),
                file: Box::new(File {
                    k3s: None,
                    ..settings.file.clone()
                }),
            });
            let removed = planned.0.contains(&Step::Run(Run::root([K3S_UNINSTALL])));
            assert_eq!(forgotten, removed && origin.is_some(), "{origin:?}");
            (removed, said)
        };
        // A fresh install's K3s, and one from before config.json recorded it, go with no flag.
        let (created, _) = removes(Some(K3sOrigin::Created), false);
        let (unrecorded, _) = removes(None, false);
        let (adopted, said) = removes(Some(K3sOrigin::Adopted), false);
        let (asked, _) = removes(Some(K3sOrigin::Adopted), true);
        fs::remove_dir_all(&root).unwrap();
        assert!(created);
        assert!(unrecorded);
        assert!(!adopted);
        assert!(
            said.contains("K3s, which l8s install found running here")
                && said.contains("l8s uninstall --remove-k3s removes them"),
            "{said}"
        );
        assert!(asked);
    }

    // A broken registries.yaml record matters only where l8s edits the file, not where K3s's
    // uninstall removes it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_broken_registries_record_doesn_t_stop_k3s_s_removal() {
        let root = root("broken-registries", &[K3S_UNINSTALL, KERNEL_BEFORE]);
        fs::create_dir_all(root.join("etc/rancher/k3s")).unwrap();
        fs::write(
            root.join(REGISTRIES_OWNED.trim_start_matches('/')),
            "not json",
        )
        .unwrap();
        let here = ThisHost::this(&ours(), None, &root);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(here.k3s, SERVER);
        assert!(here.registries.is_err());
        assert!(!here.edits_registries(KeepK3s::No));
        assert!(here.edits_registries(KeepK3s::Yes));
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn helm_test_s_kept_pod_and_network_policy_go_with_the_leftovers() {
        let path = std::env::var("L8S_KUBECONFIG")
            .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
        let config = kube::Config::from_custom_kubeconfig(
            kube::config::Kubeconfig::read_from(&path).unwrap(),
            &kube::config::KubeConfigOptions::default(),
        )
        .await
        .unwrap();
        let client = Client::try_from(config).unwrap();
        let name = format!("l8s-uninstall-test-kept-{}", std::process::id());
        let namespaces: Api<Namespace> = Api::all(client.clone());
        namespaces
            .create(
                &kube::api::PostParams::default(),
                &serde_json::from_value(json!({"metadata": {"name": name}})).unwrap(),
            )
            .await
            .unwrap();
        // As helm test leaves them, labeled as the chart labels them.
        let labels = json!({
            "app.kubernetes.io/name": "l8s",
            "app.kubernetes.io/instance": "lemonade",
            "app.kubernetes.io/component": "test"
        });
        let pins = fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.github/pins/Dockerfile"),
        )
        .unwrap();
        let busybox = pins
            .split_whitespace()
            .find(|word| word.starts_with("docker.io/library/busybox:"))
            .unwrap();
        Api::<Pod>::namespaced(client.clone(), &name)
            .create(
                &kube::api::PostParams::default(),
                &serde_json::from_value(json!({
                    "metadata": {"name": "lemonade-test", "labels": labels},
                    "spec": {
                        "restartPolicy": "Never",
                        "containers": [{"name": "test", "image": busybox, "command": ["sleep", "3600"]}]
                    }
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        Api::<NetworkPolicy>::namespaced(client.clone(), &name)
            .create(
                &kube::api::PostParams::default(),
                &serde_json::from_value(json!({
                    "metadata": {"name": "lemonade-test", "labels": labels},
                    "spec": {"podSelector": {"matchLabels": labels}}
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let deleted = delete_leftovers(client.clone(), &name, "lemonade", false).await;
        let policy = Api::<NetworkPolicy>::namespaced(client.clone(), &name)
            .get_opt("lemonade-test")
            .await
            .unwrap();
        namespaces
            .delete(&name, &DeleteParams::default())
            .await
            .unwrap();
        deleted.unwrap();
        assert!(policy.is_none(), "{policy:?}");
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn a_namespace_holding_anything_else_stays_whatever_its_kind() {
        let path = std::env::var("L8S_KUBECONFIG")
            .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
        let config = kube::Config::from_custom_kubeconfig(
            kube::config::Kubeconfig::read_from(&path).unwrap(),
            &kube::config::KubeConfigOptions::default(),
        )
        .await
        .unwrap();
        let client = Client::try_from(config).unwrap();
        let name = format!("l8s-uninstall-test-{}", std::process::id());
        let namespaces: Api<Namespace> = Api::all(client.clone());
        namespaces
            .create(
                &kube::api::PostParams::default(),
                &serde_json::from_value(serde_json::json!({"metadata": {"name": name}})).unwrap(),
            )
            .await
            .unwrap();
        // A kind no fixed list of l8s's names: someone else's policy.
        Api::<NetworkPolicy>::namespaced(client.clone(), &name)
            .create(
                &kube::api::PostParams::default(),
                &serde_json::from_value(serde_json::json!({
                    "metadata": {"name": "theirs"},
                    "spec": {"podSelector": {}}
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        delete_namespace(client.clone(), &name).await.unwrap();
        let kept = namespaces.get(&name).await.unwrap();
        namespaces
            .delete(&name, &DeleteParams::default())
            .await
            .unwrap();
        assert_eq!(kept.metadata.deletion_timestamp, None);
        // With nothing but what Kubernetes puts in every namespace, it goes.
        let empty = format!("{name}-empty");
        namespaces
            .create(
                &kube::api::PostParams::default(),
                &serde_json::from_value(serde_json::json!({"metadata": {"name": empty}})).unwrap(),
            )
            .await
            .unwrap();
        delete_namespace(client.clone(), &empty).await.unwrap();
        let going = namespaces.get_opt(&empty).await.unwrap();
        assert!(going.is_none_or(|n| n.metadata.deletion_timestamp.is_some()));
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn a_namespace_s_kinds_are_read_while_a_definition_comes_and_goes() {
        let path = std::env::var("L8S_KUBECONFIG")
            .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
        let config = kube::Config::from_custom_kubeconfig(
            kube::config::Kubeconfig::read_from(&path).unwrap(),
            &kube::config::KubeConfigOptions::default(),
        )
        .await
        .unwrap();
        let client = Client::try_from(config).unwrap();
        let group = format!("l8s-race-{}.example.com", std::process::id());
        let definition_name = format!("races.{group}");
        let definitions: Api<CustomResourceDefinition> = Api::all(client.clone());
        let definition: CustomResourceDefinition = serde_json::from_value(serde_json::json!({
            "metadata": {"name": definition_name},
            "spec": {
                "group": group,
                "scope": "Namespaced",
                "names": {"plural": "races", "kind": "Race"},
                "versions": [{"name": "v1", "served": true, "storage": true, "schema": {"openAPIV3Schema": {"type": "object"}}}]
            }
        }))
        .unwrap();
        // As another install, or another test, adds and removes its kinds while uninstall reads them.
        let churn = tokio::spawn({
            let (definitions, definition_name) = (definitions.clone(), definition_name.clone());
            async move {
                loop {
                    let _ = definitions
                        .create(&kube::api::PostParams::default(), &definition)
                        .await;
                    let _ = definitions
                        .delete(&definition_name, &DeleteParams::default())
                        .await;
                }
            }
        });
        let name = format!("l8s-uninstall-race-{}", std::process::id());
        let mut failed = Vec::new();
        for _ in 0..40 {
            if let Err(e) = delete_namespace(client.clone(), &name).await {
                failed.push(e);
            }
        }
        churn.abort();
        let _ = definitions
            .delete(&definition_name, &DeleteParams::default())
            .await;
        assert!(failed.is_empty(), "{} of 40: {failed:?}", failed.len());
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn the_gateway_s_certificate_goes_with_cert_manager_s_kept_ca_certificate_or_without_cert_manager()
     {
        let path = std::env::var("L8S_KUBECONFIG")
            .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
        let config = kube::Config::from_custom_kubeconfig(
            kube::config::Kubeconfig::read_from(&path).unwrap(),
            &kube::config::KubeConfigOptions::default(),
        )
        .await
        .unwrap();
        let client = Client::try_from(config).unwrap();
        let name = format!("l8s-certificate-test-{}", std::process::id());
        let namespaces: Api<Namespace> = Api::all(client.clone());
        namespaces
            .create(
                &kube::api::PostParams::default(),
                &serde_json::from_value(serde_json::json!({"metadata": {"name": name}})).unwrap(),
            )
            .await
            .unwrap();
        let secrets = Api::<Secret>::namespaced(client.clone(), &name);
        for secret in ["lemonade-gateway-tls", "lemonade-gateway-ca"] {
            secrets
                .create(
                    &kube::api::PostParams::default(),
                    &serde_json::from_value(serde_json::json!({"metadata": {"name": secret}}))
                        .unwrap(),
                )
                .await
                .unwrap();
        }
        let certificates = Api::<DynamicObject>::namespaced_with(
            client.clone(),
            &name,
            &ApiResource::from_gvk(&GroupVersionKind::gvk(
                "cert-manager.io",
                "v1",
                "Certificate",
            )),
        );
        // As the chart leaves it after an uninstall, where the cluster has cert-manager.
        let made = certificates
            .create(
                &kube::api::PostParams::default(),
                &serde_json::from_value(serde_json::json!({
                    "apiVersion": "cert-manager.io/v1",
                    "kind": "Certificate",
                    "metadata": {"name": "lemonade-gateway-ca"},
                    "spec": {
                        "isCA": true,
                        "commonName": "Lemonnetes lemonade CA",
                        "secretName": "lemonade-gateway-ca",
                        "issuerRef": {"name": "lemonade-gateway-selfsigned", "kind": "Issuer"}
                    }
                }))
                .unwrap(),
            )
            .await;
        let cert_manager = match made {
            Ok(_) => true,
            Err(kube::Error::Api(status)) if status.code == 404 => false,
            Err(e) => panic!("{e}"),
        };
        delete_certificate(client.clone(), &name, "lemonade")
            .await
            .unwrap();
        let left = [
            secrets
                .get_opt("lemonade-gateway-tls")
                .await
                .unwrap()
                .is_some(),
            secrets
                .get_opt("lemonade-gateway-ca")
                .await
                .unwrap()
                .is_some(),
            cert_manager
                && certificates
                    .get_opt("lemonade-gateway-ca")
                    .await
                    .unwrap()
                    .is_some_and(|c| c.metadata.deletion_timestamp.is_none()),
        ];
        namespaces
            .delete(&name, &DeleteParams::default())
            .await
            .unwrap();
        assert_eq!(left, [false; 3], "cert-manager: {cert_manager}");
    }

    // K3s keeps its agent directory for root alone, so l8s may not see into it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_staged_image_l8s_can_t_look_for_is_removed_anyway() {
        use std::os::unix::fs::PermissionsExt;
        let root = root(
            "unreadable-images",
            &[K3S_UNINSTALL, KERNEL_BEFORE, GATEWAY_ARCHIVE],
        );
        let images = root.join(GATEWAY_ARCHIVE.trim_start_matches('/'));
        let images = images.parent().unwrap();
        fs::set_permissions(images, fs::Permissions::from_mode(0o000)).unwrap();
        let here = ThisHost::this(&ours(), None, &root);
        fs::set_permissions(images, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(&root).unwrap();
        assert!(here.gateway_archive);
    }

    #[test]
    fn a_restart_asked_for_comes_whether_or_not_registries_yaml_changes() {
        let restarted = Options {
            keep_k3s: KeepK3s::Restarted,
            ..Options::default()
        };
        // As on a second run, once the first took l8s's entries out and the restart failed.
        let argvs: Vec<String> = plan(&host(SERVER, false), restarted, &ours())
            .0
            .iter()
            .filter_map(|step| match step {
                Step::Run(run) => Some(run.argv.join(" ")),
                _ => None,
            })
            .collect();
        assert!(
            argvs.contains(&"systemctl restart k3s".to_owned()),
            "{argvs:?}"
        );
    }

    #[test]
    fn under_openrc_k3s_restarts_with_rc_service() {
        let restarted = Options {
            keep_k3s: KeepK3s::Restarted,
            ..Options::default()
        };
        let openrc = ThisHost {
            systemd: false,
            ..host(K3s::Agent { present: true }, false)
        };
        let argvs: Vec<String> = plan(&openrc, restarted, &ours())
            .0
            .iter()
            .filter_map(|step| match step {
                Step::Run(run) => Some(run.argv.join(" ")),
                _ => None,
            })
            .collect();
        assert!(
            argvs.contains(&"rc-service k3s-agent restart".to_owned()),
            "{argvs:?}"
        );
    }

    #[test]
    fn the_gateway_s_staged_image_goes_wherever_k3s_stays_or_never_started() {
        let staged = |k3s: K3s| ThisHost {
            gateway_archive: true,
            ..host(k3s, false)
        };
        let removes = |here: &ThisHost, options: Options| {
            plan(here, options, &ours()).0.iter().any(|step| {
                matches!(step, Step::Run(run) if run.argv.iter().any(|arg| arg == GATEWAY_ARCHIVE))
            })
        };
        let kept = Options {
            keep_k3s: KeepK3s::Yes,
            ..Options::default()
        };
        assert!(removes(&staged(SERVER), kept));
        assert!(removes(&staged(K3s::Left), Options::default()));
        assert!(removes(
            &staged(K3s::Server { present: false }),
            Options::default()
        ));
        // K3s's own uninstall deletes its images directory with the rest.
        assert!(!removes(&staged(SERVER), Options::default()));
        assert!(!removes(&host(SERVER, false), kept));
    }

    #[test]
    fn the_kernel_s_settings_go_back_only_by_l8s_s_record_and_once_no_kubelet_runs() {
        let root = root("kernel-restore", &[KUBELET_SYSCTLS_FILE]);
        assert_eq!(kernel_restore(&root), []);
        fs::write(
            root.join(KERNEL_BEFORE.trim_start_matches('/')),
            "kernel.panic=0\n",
        )
        .unwrap();
        let process = root.join("proc/4242");
        fs::create_dir_all(&process).unwrap();
        fs::write(process.join("cmdline"), "/usr/bin/kubelet\0--v=2\0").unwrap();
        assert_eq!(kernel_restore(&root), []);
        fs::remove_dir_all(&process).unwrap();
        let argvs: Vec<String> = kernel_restore(&root)
            .iter()
            .map(|run| format!("{} {}", run.root, run.argv.join(" ")))
            .collect();
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            argvs,
            [
                format!("true rm -f {KUBELET_SYSCTLS_FILE}"),
                format!("true sysctl -p {KERNEL_BEFORE}"),
                format!("true rm -f {KERNEL_BEFORE}"),
            ]
        );
    }

    // Only Linux builds a Linux plan; elsewhere its paths take that OS's separators.
    #[cfg(unix)]
    #[test]
    fn on_k3s_l8s_installed_it_removes_k3s_which_takes_the_release_and_l8s_s_files() {
        golden(
            "uninstall-linux",
            &plan(&host(SERVER, true), Options::default(), &ours()),
        );
    }

    #[cfg(unix)]
    #[test]
    fn keeping_k3s_it_keeps_the_device_plugin_and_removes_the_service_lb_label_and_no_host_file() {
        let options = Options {
            remove_models: true,
            keep_k3s: KeepK3s::Yes,
            remove_k3s: false,
            force_agents: false,
            keys: Keys::Remove,
        };
        golden(
            "uninstall-linux-keep-k3s-remove-all",
            &plan(&host(SERVER, false), options, &ours()),
        );
    }

    #[cfg(unix)]
    #[test]
    fn keeping_k3s_it_still_runs_gpu_processes_at_once_again_with_the_release_gone() {
        for keep_k3s in [KeepK3s::Yes, KeepK3s::Restarted] {
            let options = Options {
                keep_k3s,
                ..Options::default()
            };
            // The release's own pods are gone, but another release's may still want them isolated.
            let kept = plan(&host(SERVER, true), options, &ours());
            assert_eq!(kept.0.last(), Some(&Step::GpuIsolationLeft), "{kept}");
            assert!(
                !kept.to_string().contains("enforce_isolation < [0]"),
                "{kept}"
            );
            for here in [host(SERVER, false), host(K3s::Elsewhere, true)] {
                let none = plan(&here, options, &settings(None, Some("remote"))).to_string();
                assert!(!none.contains("GPU isolation"), "{none}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn once_k3s_is_gone_a_rerun_finishes_the_host_files_alone() {
        golden(
            "uninstall-linux-after-k3s",
            &plan(
                &host(K3s::Server { present: false }, true),
                Options::default(),
                &ours(),
            ),
        );
    }

    #[cfg(unix)]
    #[test]
    fn on_a_cluster_l8s_didn_t_install_it_removes_the_release_and_its_leftovers_alone() {
        golden(
            "uninstall-no-k3s",
            &plan(
                &host(K3s::Elsewhere, true),
                Options::default(),
                &settings(None, None),
            ),
        );
    }

    #[cfg(unix)]
    #[test]
    fn on_a_joined_host_it_removes_k3s_s_agent_join_s_files_and_firewall_rules_and_no_release() {
        let planned = plan(
            &host(K3s::Agent { present: true }, true),
            Options::default(),
            &ours(),
        );
        golden("uninstall-joined", &planned);
        let kept = Options {
            keep_k3s: KeepK3s::Yes,
            ..Options::default()
        };
        assert_eq!(
            plan(&host(K3s::Agent { present: true }, true), kept, &ours()),
            Plan::default()
        );
    }

    #[cfg(unix)]
    #[test]
    fn with_no_k3s_it_removes_the_files_only_l8s_writes_and_no_release() {
        golden(
            "uninstall-left",
            &plan(
                &host(K3s::Left, false),
                Options::default(),
                &settings(None, None),
            ),
        );
    }

    /// Runs the commands of `steps` root runs as root would, on the host whose root directory is
    /// `root`.
    fn run_as_root(root: &Path, steps: &[Step]) {
        for step in steps {
            let Step::Run(run) = step else { continue };
            if !run.root {
                continue;
            }
            let mut run = run.clone();
            run.root = false;
            run.argv = run
                .argv
                .iter()
                .map(|arg| {
                    if arg.starts_with("/etc/") {
                        root.join(arg.trim_start_matches('/')).display().to_string()
                    } else {
                        arg.clone()
                    }
                })
                .collect();
            run.run(None).unwrap();
        }
    }

    // Only Linux finds K3s.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_install_stopped_after_writing_the_gpu_rule_alone_is_left_to_finish_here() {
        let root = root("gpu-rule-left", &[]);
        let rule = root.join(GPU_ISOLATION_RULE.trim_start_matches('/'));
        fs::create_dir_all(rule.parent().unwrap()).unwrap();
        fs::write(&rule, GPU_ISOLATION_UDEV).unwrap();
        let k3s = |settings: &Settings| ThisHost::this(settings, None, &root).k3s;
        assert_eq!(k3s(&settings(None, None)), K3s::Left);
        // A release on another cluster, as --context names, is that cluster's to uninstall.
        assert_eq!(k3s(&settings(None, Some("remote"))), K3s::Elsewhere);
        // An admin's rule there is no sign of l8s's.
        fs::write(&rule, "# the admin's\n").unwrap();
        assert_eq!(k3s(&settings(None, None)), K3s::Elsewhere);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_gpu_setting_that_can_t_be_read_stops_the_uninstall_before_it_removes_anything() {
        let mut here = host(SERVER, true);
        here.gpus[0].partitions = Some(Err("Permission denied".to_owned()));
        let refused = super::plan(&here, Options::default(), &ours()).unwrap_err();
        assert!(refused.contains("l8s keeps"), "{refused}");
    }

    // Only Linux finds K3s.
    #[cfg(target_os = "linux")]
    #[test]
    fn it_removes_the_gpu_isolation_rule_install_wrote_and_runs_gpu_processes_at_once_again() {
        let root = root("gpu-isolation", &[K3S_UNINSTALL, KERNEL_BEFORE]);
        let device = root.join("sys/class/drm/card1/device");
        let isolation = device.join("enforce_isolation");
        fs::create_dir_all(&device).unwrap();
        fs::write(&isolation, "0\n").unwrap();
        fs::write(device.join("run_cleaner_shader"), "").unwrap();
        let amdgpu = root.join("sys/bus/pci/drivers/amdgpu");
        fs::create_dir_all(&amdgpu).unwrap();
        std::os::unix::fs::symlink(&amdgpu, device.join("driver")).unwrap();
        run_as_root(
            &root,
            &GpuIsolation::On
                .steps(&AmdGpu::all(&root.join("sys")), GpuRule::Absent)
                .unwrap(),
        );
        let rule = root.join(GPU_ISOLATION_RULE.trim_start_matches('/'));
        assert_eq!(fs::read_to_string(&rule).unwrap(), GPU_ISOLATION_UDEV);
        assert_eq!(fs::read_to_string(&isolation).unwrap(), "1\n");
        let here = ThisHost::this(&ours(), None, &root);
        assert_eq!(
            here.gpus,
            [AmdGpu {
                device,
                partitions: Some(Ok(1)),
                cleaner: true,
            }]
        );
        let undone: Vec<Step> = plan(&here, Options::default(), &ours())
            .0
            .into_iter()
            .filter(|step| {
                matches!(step, Step::Run(run) if run.argv.iter().any(|arg| arg.ends_with("enforce_isolation") || arg == GPU_ISOLATION_RULE))
            })
            .collect();
        assert_eq!(undone.len(), 2, "{undone:?}");
        run_as_root(&root, &undone);
        let left = (rule.exists(), fs::read_to_string(&isolation).unwrap());
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(left, (false, "0\n".to_owned()));
    }

    // Only Linux finds K3s.
    #[cfg(target_os = "linux")]
    #[test]
    fn keeping_k3s_it_leaves_registries_yaml_as_l8s_found_it_with_what_you_changed_since() {
        const YOURS: &str = "mirrors:\n  docker.io:\n    endpoint:\n      - \"https://mirror.example.lan:5000\"\nconfigs:\n  \"mirror.example.lan:5000\":\n    auth:\n      username: alice\n      password: \"0123\"\n";
        let yours: Value = serde_saphyr::from_str(YOURS).unwrap();
        let mut changed = yours.clone();
        changed["configs"]["mirror.example.lan:5000"]["tls"] =
            json!({"insecure_skip_verify": false});
        let keep = Options {
            keep_k3s: KeepK3s::Yes,
            ..Options::default()
        };
        for (name, before, since) in [
            ("registries-as-found", Some(YOURS), None),
            ("registries-changed", Some(YOURS), Some(&changed)),
            ("registries-none", None, None),
        ] {
            let root = root(name, &[K3S_UNINSTALL, KERNEL_BEFORE, REGISTRY_CA]);
            let registries = root.join(REGISTRIES.trim_start_matches('/'));
            if let Some(before) = before {
                fs::write(&registries, before).unwrap();
            }
            let existing = Existing {
                text: before.map(str::to_owned),
                ..Existing::default()
            };
            run_as_root(
                &root,
                &registries_steps(&existing, "server.example.lan:30500").unwrap(),
            );
            assert_ne!(fs::read_to_string(&registries).ok().as_deref(), before);
            if let Some(since) = since {
                let mut file: Value =
                    serde_saphyr::from_str(&fs::read_to_string(&registries).unwrap()).unwrap();
                file["configs"]["mirror.example.lan:5000"]["tls"] =
                    since["configs"]["mirror.example.lan:5000"]["tls"].clone();
                fs::write(&registries, serde_json::to_string(&file).unwrap()).unwrap();
            }
            let here = ThisHost::this(&ours(), None, &root);
            assert_eq!(here.k3s, SERVER, "{name}");
            run_as_root(&root, &plan(&here, keep, &ours()).0);
            let after = fs::read_to_string(&registries).ok();
            // Others' entries may hold a registry's password.
            let mode = fs::metadata(&registries)
                .ok()
                .map(|file| std::os::unix::fs::PermissionsExt::mode(&file.permissions()) & 0o777);
            assert_eq!(mode, before.map(|_| 0o600), "{name}");
            let left: Vec<bool> = [REGISTRIES_BACKUP, REGISTRIES_OWNED, REGISTRY_CA]
                .iter()
                .map(|path| root.join(path.trim_start_matches('/')).exists())
                .collect();
            fs::remove_dir_all(&root).unwrap();
            assert_eq!(left, [false; 3], "{name}");
            match (before, since) {
                (_, Some(since)) => assert_eq!(
                    serde_saphyr::from_str::<Value>(&after.unwrap()).unwrap(),
                    *since,
                    "{name}"
                ),
                (before, None) => assert_eq!(after.as_deref(), before, "{name}"),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn keeping_k3s_it_takes_l8s_s_entries_out_of_registries_yaml_and_restarts_k3s_if_asked() {
        let mut here = host(SERVER, false);
        here.registries = Ok(Some(Unmerged::Backup));
        let options = Options {
            keep_k3s: KeepK3s::Restarted,
            ..Options::default()
        };
        golden(
            "uninstall-linux-keep-k3s-registries",
            &plan(&here, options, &ours()),
        );
        let said = kept(&here, options, &ours(), false);
        assert!(said.contains("and restarted k3s, which reads it"), "{said}");
        let said = kept(
            &here,
            Options {
                keep_k3s: KeepK3s::Yes,
                ..Options::default()
            },
            &ours(),
            false,
        );
        assert!(
            said.contains("sudo systemctl restart k3s applies that now"),
            "{said}"
        );
    }

    #[test]
    fn the_pod_policy_s_hook_copy_is_named_as_the_chart_names_it() {
        assert_eq!(
            pods_first("lemonade", "lemonade"),
            "l8s-lemonade-lemonade-lemonade-pods-first"
        );
        // The chart's l8s.clusterName: trunc 63, then trimSuffix "-".
        let namespace = "n".repeat(55);
        assert_eq!(
            pods_first(&namespace, "ai"),
            format!("l8s-{namespace}-ai-lemonade-pods-first")
        );
        assert_eq!(
            pods_first(&namespace, "ab-cd"),
            format!("l8s-{namespace}-ab-lemonade-pods-first")
        );
    }

    #[test]
    fn a_namespace_s_kinds_come_from_current_discovery_alone() {
        // As k0s v1.37.2 answered /api and /apis, trimmed to a few kinds, and with an APIService
        // whose Service isn't there.
        let core = json!({"metadata": {}, "versions": [{"version": "v1", "freshness": "Current", "resources": [
            {"resource": "configmaps", "responseKind": {"group": "", "version": "", "kind": "ConfigMap"}, "scope": "Namespaced", "verbs": ["create", "delete", "get", "list", "watch"]},
            {"resource": "events", "responseKind": {"group": "", "version": "", "kind": "Event"}, "scope": "Namespaced", "verbs": ["create", "get", "list", "watch"]},
            {"resource": "nodes", "responseKind": {"group": "", "version": "", "kind": "Node"}, "scope": "Cluster", "verbs": ["create", "get", "list", "watch"]}
        ]}]});
        let networking = json!({"metadata": {"name": "networking.k8s.io"}, "versions": [{"version": "v1", "freshness": "Current", "resources": [
            {"resource": "networkpolicies", "responseKind": {"group": "", "version": "", "kind": "NetworkPolicy"}, "scope": "Namespaced", "verbs": ["create", "get", "list", "watch"]}
        ]}]});
        let stale = json!({"metadata": {"name": "stale.l8s-test.example.com"}, "versions": [{"version": "v1", "freshness": "Stale"}]});
        let groups = |values: &[&Value]| -> Vec<APIGroupDiscovery> {
            values
                .iter()
                .map(|value| serde_json::from_value((*value).clone()).unwrap())
                .collect()
        };
        let kinds = namespaced_kinds(&groups(&[&core, &networking])).unwrap();
        assert_eq!(
            kinds
                .iter()
                .map(|kind| format!("{} {}", kind.api_version, kind.plural))
                .collect::<Vec<_>>(),
            ["v1 configmaps", "networking.k8s.io/v1 networkpolicies"]
        );
        // A stale group may hold kinds discovery no longer lists, so no list of them is whole.
        let why = namespaced_kinds(&groups(&[&core, &networking, &stale])).unwrap_err();
        assert!(why.contains("stale.l8s-test.example.com/v1"), "{why}");
        let mut unnamed = core.clone();
        unnamed["versions"][0]["resources"][0]["scope"] = Value::Null;
        assert!(namespaced_kinds(&groups(&[&unnamed])).is_err());
        // An APIService that serves only a subresource lists its parent with no kind, as
        // apidiscovery/v2 allows, and no list verb, so it holds no object to keep a namespace.
        let subresources = json!({"metadata": {"name": "custom.metrics.k8s.io"}, "versions": [{"version": "v1beta2", "freshness": "Current", "resources": [
            {"resource": "pods", "responseKind": null, "scope": "Namespaced", "verbs": [], "subresources": [
                {"subresource": "metrics", "responseKind": {"group": "custom.metrics.k8s.io", "version": "v1beta2", "kind": "MetricValueList"}, "verbs": ["get"]}
            ]},
            {"resource": "nodes", "responseKind": {}, "verbs": ["get"]}
        ]}]});
        assert_eq!(
            namespaced_kinds(&groups(&[&core, &subresources])).map(|kinds| kinds.len()),
            Ok(1)
        );
        let mut listable = subresources.clone();
        listable["versions"][0]["resources"][1]["verbs"] = json!(["list"]);
        assert!(namespaced_kinds(&groups(&[&listable])).is_err());
    }

    #[test]
    fn it_deletes_neither_default_nor_kubernetes_s_own_namespaces() {
        let all = Options {
            remove_models: true,
            keys: Keys::RemoveUnasked,
            ..Options::default()
        };
        for namespace in ["default", "kube-system", "lemonade"] {
            let settings = Settings::resolve(
                Flags {
                    namespace: Some(namespace.to_owned()),
                    ..Flags::default()
                },
                File::default(),
                Dirs {
                    config: PathBuf::from("/home/alice/.config/l8s"),
                    cache: PathBuf::from("/home/alice/.cache/l8s"),
                },
            );
            let steps = plan(&host(K3s::Elsewhere, false), all, &settings).0;
            assert_eq!(
                steps.contains(&Step::Kube(Kube::DeleteNamespace(namespace.to_owned()))),
                namespace == "lemonade",
                "{steps:?}"
            );
        }
    }

    #[test]
    fn on_windows_it_removes_the_release_and_its_leftovers_and_keeps_rancher_desktop() {
        let windows = ThisHost {
            os: Os::Windows,
            k3s: K3s::Elsewhere,
            adopted: false,
            panic_unit: false,
            gpu_isolation_rule: GpuRule::Absent,
            gpus: Vec::new(),
            timesyncd: false,
            registry_ca: false,
            registries: Ok(None),
            systemd: true,
            gateway_archive: false,
        };
        let rancher = settings(None, Some(RANCHER_DESKTOP_CONTEXT));
        let steps = plan(&windows, Options::default(), &rancher).0;
        assert!(
            matches!(
                steps.as_slice(),
                [
                    Step::Helm(_),
                    Step::Kube(Kube::Leftovers { models: false, .. })
                ]
            ),
            "{steps:?}"
        );
        let said = kept(&windows, Options::default(), &rancher, false);
        assert!(
            said.contains("Rancher Desktop and its Kubernetes, which Reset Kubernetes"),
            "{said}"
        );
    }

    #[test]
    fn it_says_what_stays_and_that_kept_keys_keep_working_after_a_reinstall() {
        let elsewhere = host(K3s::Elsewhere, false);
        let said = kept(&elsewhere, Options::default(), &settings(None, None), true);
        assert!(
            said.contains("the models' volume, lemonade-models"),
            "{said}"
        );
        assert!(
            said.contains("every key still open keeps working"),
            "{said}"
        );
        assert!(
            said.contains("the cluster, which l8s didn't install"),
            "{said}"
        );
        assert!(
            said.contains("kubectl delete -f agent-sandbox.yaml"),
            "{said}"
        );
        let removed = Options {
            remove_models: true,
            keys: Keys::RemoveUnasked,
            ..Options::default()
        };
        let said = kept(&elsewhere, removed, &settings(None, None), false);
        assert!(!said.contains("models' volume"), "{said}");
        assert!(!said.contains("Users and keys"), "{said}");
        let said = kept(&host(SERVER, false), Options::default(), &ours(), false);
        assert!(
            said.contains("removed K3s, and with all it stored, lemonade, its models"),
            "{said}"
        );
        assert!(
            said.contains("deleted the registry's CA, and its key"),
            "{said}"
        );
        let kept_k3s = Options {
            keep_k3s: KeepK3s::Yes,
            ..Options::default()
        };
        let said = kept(&host(SERVER, false), kept_k3s, &ours(), false);
        assert!(said.contains("K3s, as --keep-k3s asks"), "{said}");
        for (k3s, says) in [
            (
                K3s::Agent { present: true },
                "removed K3s's agent from this host",
            ),
            (
                K3s::Agent { present: false },
                "K3s's agent was gone from this host already",
            ),
            (K3s::Left, "K3s isn't on this host"),
            (
                K3s::Server { present: false },
                "K3s was gone from this host already",
            ),
        ] {
            let said = kept(&host(k3s, false), Options::default(), &ours(), false);
            assert!(said.contains(says), "{said}");
        }
    }

    #[test]
    fn the_firewall_rules_join_added_are_found_by_their_comments() {
        let status = "Status: active\n\n     To                         Action      From\n     --                         ------      ----\n[ 1] 22/tcp                     ALLOW IN    Anywhere\n[ 2] Anywhere on cni0           ALLOW IN    198.18.0.0/16              # K3s pods\n[ 3] Anywhere on flannel-wg     ALLOW IN    198.19.0.0/17              # K3s services\n[ 4] 51820/udp                  ALLOW IN    192.168.1.0/24             # K3s WireGuard\n[ 5] 8080                       ALLOW IN    Anywhere                   # my web server\n[10] 5001,6443/tcp              ALLOW IN    192.168.1.0/24             # K3s embedded registry\n";
        assert_eq!(join_rules(status), [2, 3, 4, 10]);
    }
}
