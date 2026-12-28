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
use kube::{Api, Client, Resource};
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::cluster::helm::helm;
use crate::cmd::install::{GATEWAY_ARCHIVE, Os};
use crate::cmd::join::{K3S_PORTS, K3S_RANGES, TOKEN_FILE};
use crate::config::Settings;
use crate::host::gpu::{AmdGpu, GpuIsolation, GpuRule};
use crate::host::k3s::{
    K3S_ADMISSION, K3S_AUDIT_POLICY, K3S_CURL_HOME, KERNEL_BEFORE, KUBELET_SYSCTLS_FILE,
    NO_PANIC_REBOOT, NO_PANIC_REBOOT_UNIT, kubelet_runs,
};
use crate::host::proxy::K3S_PROXY_ENV;
use crate::host::rancher_desktop::RANCHER_DESKTOP_CONTEXT;
use crate::host::registry::{REGISTRIES, REGISTRY_CA, is_ours};
use crate::plan::{Kube, Plan, Run, Step};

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

#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one of l8s uninstall's flags"
)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub remove_models: bool,
    /// Keeps the K3s l8s set up here, without l8s's entries in registries.yaml from its next start.
    pub keep_k3s: bool,
    pub force_agents: bool,
    pub keys: Keys,
    /// Removes without asking.
    pub yes: bool,
}

/// What happens to the Users and keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Keys {
    #[default]
    Keep,
    Remove,
}

/// What K3s l8s set up on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum K3s {
    /// None: Lemonnetes runs on a cluster the kubeconfig reaches, which l8s didn't install here.
    Elsewhere,
    /// K3s's server, which l8s install, or the several-hosts playbook, installed here, as the
    /// kubeconfig, l8s's copy of K3s's, says; `present` while its uninstall script is here.
    Server { present: bool },
    /// K3s's agent, which l8s join joined to a server's cluster, as its token shows, or neither
    /// K3s, though files only l8s install or join write are here, as after one stopped before K3s
    /// started; `present` while the agent's uninstall script is here.
    Agent { present: bool },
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
    /// The unit from `--no-panic-reboot` is here.
    pub panic_unit: bool,
    /// What holds the place of the udev rule l8s install or join writes to keep amdgpu's
    /// `enforce_isolation` at 1: only the rule as l8s wrote it is l8s's to remove.
    pub gpu_isolation_rule: GpuRule,
    /// This host's amdgpu GPUs.
    pub gpus: Vec<AmdGpu>,
    /// The registry's CA, in l8s's config directory.
    pub registry_ca: bool,
    /// systemd runs this host, rather than `OpenRC`, as K3s's install script supports both.
    pub systemd: bool,
    /// The gateway's image archive l8s install --image-archive put where K3s imports it, or
    /// perhaps there, where l8s may not look.
    pub gateway_archive: bool,
    /// registries.yaml is the one l8s writes.
    pub registries: bool,
}

impl ThisHost {
    /// What's on the host whose root directory is `root`, with `kubeconfig_env`, `KUBECONFIG`. Only
    /// files l8s alone writes show that l8s set K3s up: K3s's hardening guide has everyone write
    /// the kubelet's kernel settings.
    pub fn this(settings: &Settings, kubeconfig_env: Option<&OsStr>, root: &Path) -> Self {
        let os = Os::this();
        let [server, agent, token, before, panic_unit] = [
            K3S_UNINSTALL,
            K3S_AGENT_UNINSTALL,
            TOKEN_FILE,
            KERNEL_BEFORE,
            NO_PANIC_REBOOT_UNIT,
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
            K3s::Agent { present: false }
        } else {
            K3s::Elsewhere
        };
        let registries = os == Os::Linux
            && std::fs::read_to_string(root.join(REGISTRIES.trim_start_matches('/')))
                .is_ok_and(|text| is_ours(&text));
        Self {
            os,
            k3s,
            panic_unit,
            gpu_isolation_rule,
            gpus: if gpu_isolation_rule == GpuRule::Ours {
                AmdGpu::all(&root.join("sys"))
            } else {
                Vec::new()
            },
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

    /// Whether l8s uninstall removes the release through the cluster's API: on a cluster l8s
    /// didn't install, or on K3s's server that `keep_k3s` keeps; elsewhere, K3s's uninstall
    /// deletes all it stored, the release with it.
    fn has_release(&self, keep_k3s: bool) -> bool {
        match self.k3s {
            K3s::Elsewhere => true,
            K3s::Server { present } => present && keep_k3s,
            K3s::Agent { .. } => false,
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
    if options.keep_k3s {
        if here.gateway_archive && here.k3s == (K3s::Server { present: true }) {
            steps.push(Step::Run(Run::root(["rm", "-f", GATEWAY_ARCHIVE])));
        }
        if present && here.registries {
            steps.push(Step::Run(Run::root(["rm", "-f", REGISTRIES, REGISTRY_CA])));
        }
        // The K3s server here stays, and other releases' pods on it may still want its GPUs isolated.
        if here.k3s == (K3s::Server { present: true }) && here.gpu_isolation_rule == GpuRule::Ours {
            steps.push(Step::GpuIsolationLeft);
        }
        return Ok(Plan(steps));
    }
    let (script, joined) = match here.k3s {
        K3s::Elsewhere => return Ok(Plan(steps)),
        K3s::Server { .. } => (K3S_UNINSTALL, false),
        K3s::Agent { .. } => (K3S_AGENT_UNINSTALL, true),
    };
    if present {
        steps.push(Step::Run(Run::root([script])));
    }
    // What K3s's uninstall leaves, or all l8s wrote for K3s where it never started or is gone: an
    // install writes the server's before K3s's installer runs. The node password stays on an
    // agent, so it can join again while its Node stays on the server.
    let mut files = vec![
        "rm",
        "-f",
        TOKEN_FILE,
        K3S_PROXY_ENV,
        K3S_AUDIT_POLICY,
        K3S_ADMISSION,
    ];
    if !joined {
        files.push(K3S_NODE_PASSWORD);
    }
    if here.gateway_archive {
        files.push(GATEWAY_ARCHIVE);
    }
    if here.registries {
        files.extend([REGISTRIES, REGISTRY_CA]);
    }
    steps.extend([
        Step::Run(Run::root(files)),
        Step::Run(Run::root(["rm", "-rf", K3S_CURL_HOME])),
    ]);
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
    }
    // Last, since its record can be the last file that shows l8s set this host up: a run that
    // stops before it finds the host's cleanup still to finish.
    steps.push(Step::Kernel);
    steps.extend(config_steps(here, settings));
    Ok(Plan(steps))
}

/// The files `l8s uninstall` removes from l8s's config directory on `here`: the registry's CA, and
/// once K3s's server goes, config.json's record of it.
fn config_steps(here: &ThisHost, settings: &Settings) -> Vec<Step> {
    let mut steps = Vec::new();
    if here.registry_ca {
        steps.push(Step::Run(Run::new(
            ["rm".to_owned(), "-f".to_owned()].into_iter().chain(
                REGISTRY_CA_FILES
                    .iter()
                    .map(|file| settings.dirs.config.join(file).display().to_string()),
            ),
        )));
    }
    // With K3s's server gone, its keys, kubeconfigs, CA, and config.json name a cluster that's gone.
    if matches!(here.k3s, K3s::Server { .. }) {
        let dirs = &settings.dirs;
        steps.push(Step::Remove(vec![
            dirs.keys(&settings.namespace),
            dirs.config.join("kubeconfig"),
            dirs.config.join(format!(
                "ca-{}-{}.pem",
                settings.namespace, settings.release
            )),
            dirs.file(),
            dirs.cache.clone(),
        ]));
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
        steps.push(Step::Remove(vec![settings.dirs.keys(namespace)]));
    }
    steps
}

impl Options {
    /// Uninstalls, or with `dry_run`, prints how; then says what stays.
    pub async fn run(&self, settings: &Settings, dry_run: bool) -> Result<(), String> {
        let here = ThisHost::this(
            settings,
            env::var_os("KUBECONFIG").as_deref(),
            Path::new("/"),
        );
        let options = *self;
        let plan = plan(&here, options, settings)?;
        if dry_run {
            print!("{plan}");
            return Ok(());
        }
        if here.k3s == (K3s::Server { present: true }) && !options.keep_k3s && !options.force_agents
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
        if !options.yes
            && let Some(what) = asks(&plan)
        {
            confirm(what)?;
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

/// Asks, on a terminal, before the keys of every install on the cluster go.
/// What of a person's `plan` deletes that `l8s uninstall` asks about first: K3s, with all it stored,
/// or every User and key on the cluster.
fn asks(plan: &Plan) -> Option<&'static str> {
    plan.0.iter().find_map(|step| match step {
        Step::Run(run) if run.argv.first().map(String::as_str) == Some(K3S_UNINSTALL) => Some(
            "removes this host's K3s, with all it stored: Lemonnetes's models, Users, and keys",
        ),
        Step::Kube(Kube::Keys { .. }) => Some(
            "deletes every Lemonnetes User and key on the cluster, every install's, with the custom resource definitions",
        ),
        _ => None,
    })
}

fn confirm(what: &str) -> Result<(), String> {
    let refused = format!("l8s uninstall {what}: type yes when asked, or pass --yes");
    if !std::io::stdin().is_terminal() {
        return Err(refused);
    }
    eprint!("l8s: this {what}. Type yes to go on: ");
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
    let present = matches!(
        here.k3s,
        K3s::Server { present: true } | K3s::Agent { present: true }
    );
    let registries = if options.keep_k3s && present && here.registries {
        format!(
            "\nl8s: removed its registries.yaml, with the registry's CA it names, which K3s reads as it starts: sudo {restart} applies that now."
        )
    } else {
        String::new()
    };
    match here.k3s {
        K3s::Agent { .. } if options.keep_k3s => {
            return format!(
                "l8s: --keep-k3s keeps K3s, and the files l8s wrote for it, on this host; on the cluster's server, l8s uninstall removes Lemonnetes.{registries}"
            );
        }
        K3s::Agent { present: true } => {
            return "l8s: removed K3s's agent from this host, with the files and firewall rules l8s join added. Its Node stays on the server, NotReady: kubectl delete node <name> there removes it.".to_owned();
        }
        K3s::Agent { present: false } => {
            return format!(
                "l8s: K3s isn't on this host; removed the files and firewall rules l8s install or join left{ca}."
            );
        }
        K3s::Server { present: true } if !options.keep_k3s => {
            return format!(
                "l8s: removed K3s, and with all it stored, {release}, its models, the Users and keys, and the gateway's certificate{ca}."
            );
        }
        K3s::Server { present: false } if !options.keep_k3s => {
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
        kept.push(
            "K3s, as --keep-k3s asks, with the files l8s wrote for it, AMD's GPU device plugin, which helm -n kube-system uninstall amd-gpu removes, and the kernel's settings its kubelet needs; l8s uninstall without --keep-k3s removes them"
                .to_owned(),
        );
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
        "l8s: uninstalled {release}.\nl8s: kept {}.{}{registries}",
        kept.join("; "),
        namespace_kept(namespace)
    )
}

/// How to delete `namespace`, which uninstall keeps, as Helm does, on a line of its own; nothing for
/// `default` or Kubernetes's own.
fn namespace_kept(namespace: &str) -> String {
    if namespace == "default" || namespace.starts_with("kube-") {
        return String::new();
    }
    format!(
        "\nl8s: kept Namespace {namespace}, as helm uninstall does: kubectl delete namespace {namespace} deletes it, with all that's left in it."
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
    use crate::host::gpu::{GPU_ISOLATION_RULE, GPU_ISOLATION_UDEV};
    use crate::plan::golden;

    use crate::host::registry::registries_yaml;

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
            registry_ca: true,
            registries: false,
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
                K3s::Agent { present: false },
            ),
            (
                "unit-left",
                &[NO_PANIC_REBOOT_UNIT][..],
                &elsewhere,
                K3s::Agent { present: false },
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
            keep_k3s: true,
            ..Options::default()
        };
        assert!(removes(&staged(SERVER), kept));
        assert!(removes(
            &staged(K3s::Agent { present: false }),
            Options::default()
        ));
        assert!(removes(
            &staged(K3s::Server { present: false }),
            Options::default()
        ));
        assert!(removes(&staged(SERVER), Options::default()));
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
        let planned = plan(&host(SERVER, true), Options::default(), &ours());
        golden("uninstall-linux", &planned);
        // The keys, kubeconfigs, CA, and cache that only that K3s's cluster made good.
        assert!(
            planned.0.contains(&Step::Remove(vec![
                PathBuf::from("/home/alice/.config/l8s/keys/lemonade"),
                PathBuf::from("/home/alice/.config/l8s/kubeconfig"),
                PathBuf::from("/home/alice/.config/l8s/ca-lemonade-lemonade.pem"),
                PathBuf::from("/home/alice/.config/l8s/config.json"),
                PathBuf::from("/home/alice/.cache/l8s"),
            ])),
            "{planned}"
        );
    }

    #[test]
    fn uninstall_asks_before_it_removes_k3s_or_every_user_and_key() {
        let asked = |here: &ThisHost, options: Options| asks(&plan(here, options, &ours()));
        assert!(
            asked(&host(SERVER, false), Options::default())
                .unwrap()
                .contains("K3s")
        );
        let keep = Options {
            keep_k3s: true,
            ..Options::default()
        };
        assert_eq!(asked(&host(SERVER, false), keep), None);
        let keys = Options {
            keys: Keys::Remove,
            ..keep
        };
        assert!(
            asked(&host(SERVER, false), keys)
                .unwrap()
                .contains("every Lemonnetes User and key")
        );
        assert_eq!(
            asked(
                &host(K3s::Agent { present: true }, false),
                Options::default()
            ),
            None
        );
    }

    #[test]
    fn remove_keys_also_removes_the_keys_l8s_key_create_saved() {
        let options = Options {
            keep_k3s: true,
            keys: Keys::Remove,
            ..Options::default()
        };
        let planned = plan(&host(SERVER, false), options, &ours());
        let saved = Step::Remove(vec![ours().dirs.keys("lemonade")]);
        assert!(planned.0.contains(&saved), "{planned}");
        let kept = plan(
            &host(SERVER, false),
            Options {
                keys: Keys::Keep,
                ..options
            },
            &ours(),
        );
        assert!(!kept.0.contains(&saved), "{kept}");
    }

    #[cfg(unix)]
    #[test]
    fn keeping_k3s_it_keeps_the_device_plugin_and_removes_the_service_lb_label_and_no_host_file() {
        let options = Options {
            remove_models: true,
            keep_k3s: true,
            force_agents: false,
            keys: Keys::Remove,
            yes: false,
        };
        let all = plan(&host(SERVER, false), options, &ours()).to_string();
        for removed in [
            "the models' volume, lemonade-models",
            "remove the label svccontroller.k3s.cattle.io/enablelb=true",
            "the custom resource definitions of l8s.lemonade-server.ai",
        ] {
            assert!(all.contains(removed), "{all}");
        }
        assert!(
            !all.contains("uninstall.sh") && !all.contains("amd-gpu"),
            "{all}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn keeping_k3s_it_still_runs_gpu_processes_at_once_again_with_the_release_gone() {
        {
            let options = Options {
                keep_k3s: true,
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
        let rerun = plan(
            &host(K3s::Server { present: false }, true),
            Options::default(),
            &ours(),
        )
        .to_string();
        assert!(rerun.contains(" /etc/rancher/node/password\n"), "{rerun}");
        assert!(
            rerun.contains("sudo systemctl disable --now l8s-no-panic-reboot.service"),
            "{rerun}"
        );
        assert!(
            !rerun.contains("helm uninstall") && !rerun.contains("uninstall.sh"),
            "{rerun}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn on_a_cluster_l8s_didn_t_install_it_removes_the_release_and_its_leftovers_alone() {
        let elsewhere = plan(
            &host(K3s::Elsewhere, true),
            Options::default(),
            &settings(None, None),
        )
        .to_string();
        assert!(
            elsewhere.contains("/helm-v4.3.3/helm uninstall lemonade --wait --cascade foreground --timeout 10m --ignore-not-found --namespace lemonade\n"),
            "{elsewhere}"
        );
        assert!(!elsewhere.contains("[sudo]"), "{elsewhere}");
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
            keep_k3s: true,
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
        let left = plan(
            &host(K3s::Agent { present: false }, false),
            Options::default(),
            &settings(None, None),
        )
        .to_string();
        assert!(
            left.contains("[sudo]  sudo rm -f /etc/rancher/k3s/join-token "),
            "{left}"
        );
        assert!(left.contains("sudo ufw --force delete each rule"), "{left}");
        assert!(
            !left.contains("helm uninstall") && !left.contains("uninstall.sh"),
            "{left}"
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
        assert_eq!(k3s(&settings(None, None)), K3s::Agent { present: false });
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
    fn keeping_k3s_it_removes_its_own_registries_yaml_and_leaves_anyone_else_s() {
        const YOURS: &str =
            "mirrors:\n  docker.io:\n    endpoint:\n      - \"https://mirror.example.lan:5000\"\n";
        let keep = Options {
            keep_k3s: true,
            ..Options::default()
        };
        for (name, text, kept) in [
            (
                "registries-ours",
                registries_yaml("server.example.lan:30050"),
                false,
            ),
            ("registries-yours", YOURS.to_owned(), true),
        ] {
            let root = root(name, &[K3S_UNINSTALL, KERNEL_BEFORE, REGISTRY_CA]);
            let registries = root.join(REGISTRIES.trim_start_matches('/'));
            fs::write(&registries, &text).unwrap();
            let here = ThisHost::this(&ours(), None, &root);
            run_as_root(&root, &plan(&here, keep, &ours()).0);
            let left = [REGISTRIES, REGISTRY_CA]
                .map(|path| root.join(path.trim_start_matches('/')).exists());
            fs::remove_dir_all(&root).unwrap();
            assert_eq!(left, [kept; 2], "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn keeping_k3s_it_removes_its_registries_yaml_and_says_how_to_restart_k3s() {
        let mut here = host(SERVER, false);
        here.registries = true;
        let options = Options {
            keep_k3s: true,
            ..Options::default()
        };
        let kept_k3s = plan(&here, options, &ours()).to_string();
        assert!(
            kept_k3s.contains("[sudo]  sudo rm -f /etc/rancher/k3s/registries.yaml /etc/rancher/k3s/l8s-registry-ca.crt"),
            "{kept_k3s}"
        );
        assert!(!kept_k3s.contains("uninstall.sh"), "{kept_k3s}");
        let said = kept(&here, options, &ours(), false);
        assert!(
            said.contains("sudo systemctl restart k3s applies that now"),
            "{said}"
        );
        let openrc = ThisHost {
            systemd: false,
            ..here
        };
        let said = kept(&openrc, options, &ours(), false);
        assert!(
            said.contains("sudo rc-service k3s restart applies"),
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
    fn it_keeps_its_namespace_and_says_how_to_delete_it_unless_kubernetes_s_own() {
        let all = Options {
            remove_models: true,
            keys: Keys::Remove,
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
            let plan = plan(&host(K3s::Elsewhere, false), all, &settings).to_string();
            assert!(!plan.contains("delete Namespace"), "{plan}");
            let said = kept(&host(K3s::Elsewhere, false), all, &settings, false);
            assert_eq!(
                said.contains(&format!("kubectl delete namespace {namespace} deletes it")),
                namespace == "lemonade",
                "{said}"
            );
        }
    }

    #[test]
    fn on_windows_it_removes_the_release_and_its_leftovers_and_keeps_rancher_desktop() {
        let windows = ThisHost {
            os: Os::Windows,
            k3s: K3s::Elsewhere,
            panic_unit: false,
            gpu_isolation_rule: GpuRule::Absent,
            gpus: Vec::new(),
            registry_ca: false,
            registries: false,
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
            keys: Keys::Remove,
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
            keep_k3s: true,
            ..Options::default()
        };
        let said = kept(&host(SERVER, false), kept_k3s, &ours(), false);
        assert!(said.contains("K3s, as --keep-k3s asks"), "{said}");
        for (k3s, says) in [
            (
                K3s::Agent { present: true },
                "removed K3s's agent from this host",
            ),
            (K3s::Agent { present: false }, "K3s isn't on this host"),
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
