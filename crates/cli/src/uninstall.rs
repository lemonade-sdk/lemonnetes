//! `l8s uninstall`: the release and what it leaves in the cluster; then, where l8s installed K3s's
//! server on this host, or joined it to a cluster as K3s's agent, K3s and the files l8s wrote here,
//! with the kernel's settings as they were before. Each step finds its work done, or does it, so a
//! run that stopped partway finishes when run again.

use std::fmt::Debug;
use std::fs;
use std::io::IsTerminal;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use k8s_openapi::NamespaceResourceScope;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{
    ConfigMap, Namespace, Node, PersistentVolumeClaim, Pod, Secret, ServiceAccount,
};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use k8s_openapi::api::rbac::v1::{Role, RoleBinding};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams};
use kube::{Api, Client, Resource};
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::config::Settings;
use crate::install::{
    KERNEL_BEFORE, KUBELET_SYSCTLS_FILE, NO_PANIC_REBOOT, NO_PANIC_REBOOT_UNIT, Os,
    RANCHER_DESKTOP_CONTEXT, helm, panic_unit_here,
};
use crate::join::{K3S_PORTS, K3S_RANGES, TIMESYNCD, TOKEN_FILE};
use crate::plan::{Kube, Plan, Run, Step};

const K3S_UNINSTALL: &str = "/usr/local/bin/k3s-uninstall.sh";
const K3S_AGENT_UNINSTALL: &str = "/usr/local/bin/k3s-agent-uninstall.sh";
/// The registry's CA, which l8s install makes in its config directory for the hosts that join.
const REGISTRY_CA_FILES: [&str; 2] = ["registry-ca.key", "registry-ca.crt"];
/// The label l8s install puts on the server's Node, so K3s's load balancer keeps the gateway there.
const SERVICE_LB: &str = "svccontroller.k3s.cattle.io/enablelb";
const CONTROL_PLANE: &str = "node-role.kubernetes.io/control-plane";
/// The group of Lemonnetes's custom resources: its Users, Sessions, Models, Tools, and engines.
const GROUP: &str = "l8s.lemonade-server.ai";
/// The hook Jobs the release leaves, and the objects they use, by the components the chart labels
/// them with: the download, the GPU builds, the stop and start Jobs, and with hosts, the registry's
/// status.
const HOOK_COMPONENTS: &str = "download,scale,registry-status";
/// The namespace of the sandboxes' controller, which the tools playbook installs, not l8s.
const AGENT_SANDBOX: &str = "agent-sandbox-system";
const POLL: Duration = Duration::from_secs(2);
const PODS_END: Duration = Duration::from_mins(5);

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub remove_models: bool,
    pub keep_k3s: bool,
    pub force_agents: bool,
    pub keys: Keys,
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
    /// None: Lemonnetes runs on a cluster the kubeconfig reaches, which l8s didn't install.
    Elsewhere,
    /// K3s's server, which l8s install, or the several-hosts playbook, installed here, as the
    /// kubeconfig, l8s's copy of K3s's, says; `present` while its uninstall script is here.
    Server { present: bool },
    /// K3s's agent, which l8s join joined to a server's cluster, or the files it left; `present`
    /// while its uninstall script is here.
    Agent { present: bool },
}

/// What `l8s uninstall` finds on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThisHost {
    pub os: Os,
    pub k3s: K3s,
    /// The unit from `--no-panic-reboot` is here.
    pub panic_unit: bool,
    /// The time server l8s join set for timesyncd.
    pub timesyncd: bool,
    /// The registry's CA, in l8s's config directory.
    pub registry_ca: bool,
}

impl ThisHost {
    pub fn this(settings: &Settings) -> Self {
        let os = Os::this();
        let server = Path::new(K3S_UNINSTALL).exists();
        let ours = os == Os::Linux
            && settings.kubeconfig.as_deref()
                == Some(settings.dirs.config.join("kubeconfig").as_path());
        let left = [KUBELET_SYSCTLS_FILE, KERNEL_BEFORE, NO_PANIC_REBOOT_UNIT]
            .iter()
            .any(|path| Path::new(path).exists());
        let agent = Path::new(K3S_AGENT_UNINSTALL).exists();
        let k3s = if ours {
            K3s::Server { present: server }
        } else if os == Os::Linux
            && ((agent && Path::new(TOKEN_FILE).exists()) || (left && !server))
        {
            K3s::Agent { present: agent }
        } else {
            K3s::Elsewhere
        };
        Self {
            os,
            k3s,
            panic_unit: os == Os::Linux && panic_unit_here(),
            timesyncd: Path::new(TIMESYNCD).exists(),
            registry_ca: settings.dirs.config.join(REGISTRY_CA_FILES[0]).exists(),
        }
    }
}

/// The plan for `options` on `here`: on a cluster's server, or one l8s didn't install, the release
/// and its leftovers, unless the K3s l8s installed has gone already, with all that ran on it; then,
/// to remove K3s's server or agent, K3s, and the files l8s install or join wrote here.
pub fn plan(here: ThisHost, options: Options, settings: &Settings) -> Plan {
    let namespace = &settings.namespace;
    let release = &settings.release;
    let mut steps = Vec::new();
    if let K3s::Elsewhere | K3s::Server { present: true } = here.k3s {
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
        if here.k3s == (K3s::Server { present: true }) && options.keep_k3s {
            steps.push(Step::Helm(helm(
                settings,
                ["uninstall", "amd-gpu", "--ignore-not-found"],
                "kube-system",
            )));
            steps.push(Step::Kube(Kube::ServiceLb));
        }
        if options.keys != Keys::Keep {
            steps.push(Step::Kube(Kube::Keys {
                namespace: namespace.clone(),
                release: release.clone(),
            }));
            if options.remove_models {
                steps.push(Step::Kube(Kube::DeleteNamespace(namespace.clone())));
            }
        }
    }
    if options.keep_k3s {
        return Plan(steps);
    }
    match here.k3s {
        K3s::Elsewhere => {}
        K3s::Server { present } => {
            if present {
                steps.push(Step::Run(Run::root([K3S_UNINSTALL])));
            }
            steps.extend(kubelet_files(here.panic_unit));
            steps.push(Step::Run(Run::new(
                ["rm".to_owned(), "-f".to_owned()].into_iter().chain(
                    REGISTRY_CA_FILES
                        .iter()
                        .map(|file| settings.dirs.config.join(file).display().to_string()),
                ),
            )));
        }
        K3s::Agent { present } => {
            if present {
                steps.push(Step::Run(Run::root([K3S_AGENT_UNINSTALL])));
            }
            steps.extend(kubelet_files(here.panic_unit));
            steps.push(Step::JoinFirewall);
            if here.timesyncd {
                steps.extend([
                    Step::Run(Run::root(["rm", "-f", TIMESYNCD])),
                    Step::Run(Run::root(["systemctl", "restart", "systemd-timesyncd"])),
                ]);
            }
        }
    }
    Plan(steps)
}

/// Once K3s is gone: the no-panic-reboot unit, if `panic_unit`; the kubelet's kernel settings
/// file; and the kernel's settings as they were before.
fn kubelet_files(panic_unit: bool) -> Vec<Step> {
    let mut steps = Vec::new();
    if panic_unit {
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
    steps.push(Step::Run(Run::root(["rm", "-f", KUBELET_SYSCTLS_FILE])));
    steps.push(Step::Kernel);
    steps
}

impl Options {
    /// Uninstalls, or with `dry_run`, prints how; then says what stays.
    pub async fn run(&self, settings: &Settings, dry_run: bool) -> Result<(), String> {
        let here = ThisHost::this(settings);
        let plan = plan(here, *self, settings);
        if dry_run {
            print!("{plan}");
            return Ok(());
        }
        if self.keys == Keys::Remove {
            confirm()?;
        }
        if here.k3s == (K3s::Server { present: true }) && !self.keep_k3s && !self.force_agents {
            let client = settings.client(false).await?;
            let agents: Vec<String> = Api::<Node>::all(client)
                .list(&ListParams::default())
                .await
                .map_err(|e| format!("listing the cluster's Nodes: {e}"))?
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
        let sandbox = if here.k3s == K3s::Elsewhere
            || (here.k3s == (K3s::Server { present: true }) && self.keep_k3s)
        {
            Api::<Namespace>::all(settings.client(false).await?)
                .get_opt(AGENT_SANDBOX)
                .await
                .map_err(|e| format!("reading Namespace {AGENT_SANDBOX}: {e}"))?
                .is_some()
        } else {
            false
        };
        eprintln!("{}", kept(here, *self, settings, sandbox));
        Ok(())
    }
}

/// Asks, on a terminal, before the keys of every install on the cluster go.
fn confirm() -> Result<(), String> {
    let refused = "l8s uninstall --remove-keys deletes every Lemonnetes User and key on the cluster, every install's, with the custom resource definitions: type yes when asked, or pass --yes".to_owned();
    if !std::io::stdin().is_terminal() {
        return Err(refused);
    }
    eprint!(
        "l8s: --remove-keys deletes Lemonnetes's custom resource definitions, and with them every User and key on this cluster, every install's. Type yes to go on: "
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
pub fn kept(here: ThisHost, options: Options, settings: &Settings, sandbox: bool) -> String {
    let namespace = &settings.namespace;
    let release = &settings.release;
    if let K3s::Agent { .. } = here.k3s {
        return if options.keep_k3s {
            "l8s: this host joined a cluster, and --keep-k3s keeps it there; on the cluster's server, l8s uninstall removes Lemonnetes.".to_owned()
        } else {
            "l8s: removed K3s's agent from this host, with the files and firewall rules l8s join added, and set the kernel's settings back. Its Node stays on the server, NotReady: kubectl delete node <name> there removes it.".to_owned()
        };
    }
    let mut lines = vec![format!("l8s: uninstalled {release}.")];
    if let K3s::Server { .. } = here.k3s
        && !options.keep_k3s
    {
        lines.push(format!(
            "l8s: K3s's uninstall deleted the models, the Users and keys, and the gateway's certificate, with all K3s stored{}.",
            if here.registry_ca {
                "; l8s deleted the registry's CA, and its key, from its config directory"
            } else {
                ""
            }
        ));
        return lines.join("\n");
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
            "K3s, as --keep-k3s asks, with the files l8s wrote for it, the registry's CA among them, and the kernel's settings its kubelet needs; l8s uninstall without --keep-k3s removes them"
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
    lines.push(format!("l8s: kept {}.", kept.join("; ")));
    lines.join("\n")
}

/// Sets the kernel's settings back to what they were before l8s install or join first changed them,
/// as `KERNEL_BEFORE` recorded, or with no record, to the distribution's own; unless a kubelet that
/// checks them, as `--protect-kernel-defaults` has it, still runs here, as another K3s's or RKE2's.
pub fn restore_kernel() -> Result<(), String> {
    if let Some(kubelet) = checking_kubelet(Path::new("/proc")) {
        eprintln!(
            "l8s: kept the kernel's settings as they are: {kubelet} runs here with --protect-kernel-defaults, and would stop on others"
        );
        return Ok(());
    }
    if Path::new(KERNEL_BEFORE).exists() {
        Run::root(["sysctl", "-p", KERNEL_BEFORE]).run()?;
        Run::root(["rm", "-f", KERNEL_BEFORE]).run()
    } else {
        Run::root(["sysctl", "--system"]).run()
    }
}

/// A process under `proc` whose command line passes `--protect-kernel-defaults`, as a kubelet's, or
/// K3s's, which hands it on to its own: its command and process ID.
fn checking_kubelet(proc: &Path) -> Option<String> {
    fs::read_dir(proc).ok()?.flatten().find_map(|entry| {
        let pid = entry.file_name().to_string_lossy().parse::<u32>().ok()?;
        let line = fs::read(entry.path().join("cmdline")).ok()?;
        let args: Vec<String> = line
            .split(|byte| *byte == 0)
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();
        args.iter()
            .any(|arg| {
                arg == "--protect-kernel-defaults" || arg == "--protect-kernel-defaults=true"
            })
            .then(|| {
                format!(
                    "{} (process {pid})",
                    args.first().map_or("", String::as_str)
                )
            })
    })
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
        Run::root(["ufw", "--force", "delete", &number.to_string()]).run()?;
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

/// Removes `SERVICE_LB` from each Node that has it.
pub async fn delete_service_lb_label(client: Client) -> Result<(), String> {
    let nodes = Api::<Node>::all(client);
    let labeled = nodes
        .list(&ListParams::default().labels(SERVICE_LB))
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
/// they use; zot's volume; the registry's certificate, the proxy's Secret, and the policy that
/// admits Prometheus, which you or l8s made beside the release; and with `models`, the models'
/// volume.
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
    for name in ["l8s-registry-tls", "l8s-proxy"] {
        gone(
            secrets.delete(name, &background).await.map(drop),
            "Secret",
            name,
        )?;
    }
    let metrics = format!("{release}-metrics");
    gone(
        Api::<NetworkPolicy>::namespaced(client, namespace)
            .delete(&metrics, &background)
            .await
            .map(drop),
        "NetworkPolicy",
        &metrics,
    )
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

/// Deletes the gateway's certificate in `namespace`, and Lemonnetes's custom resource definitions,
/// and so every User and key on the cluster.
pub async fn delete_keys(client: Client, namespace: &str, release: &str) -> Result<(), String> {
    let secrets = Api::<Secret>::namespaced(client.clone(), namespace);
    let background = DeleteParams::background();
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

/// Deletes Namespace `name`, if it's there.
pub async fn delete_namespace(client: Client, name: &str) -> Result<(), String> {
    gone(
        Api::<Namespace>::all(client)
            .delete(name, &DeleteParams::background())
            .await
            .map(drop),
        "Namespace",
        name,
    )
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
    use std::path::PathBuf;

    use super::*;
    use crate::config::{Dirs, File, Flags};
    use crate::plan::golden;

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

    fn host(k3s: K3s, panic_unit: bool) -> ThisHost {
        ThisHost {
            os: Os::Linux,
            k3s,
            panic_unit,
            timesyncd: true,
            registry_ca: true,
        }
    }

    const SERVER: K3s = K3s::Server { present: true };

    // Only Linux builds a Linux plan; elsewhere its paths take that OS's separators.
    #[cfg(unix)]
    #[test]
    fn on_k3s_l8s_installed_it_removes_the_release_k3s_the_kubelet_s_files_and_the_registry_s_ca() {
        golden(
            "uninstall-linux",
            &plan(host(SERVER, true), Options::default(), &ours()),
        );
    }

    #[cfg(unix)]
    #[test]
    fn keeping_k3s_it_removes_the_device_plugin_and_the_service_lb_label_and_no_host_file() {
        let options = Options {
            remove_models: true,
            keep_k3s: true,
            force_agents: false,
            keys: Keys::Remove,
        };
        golden(
            "uninstall-linux-keep-k3s-remove-all",
            &plan(host(SERVER, false), options, &ours()),
        );
    }

    #[cfg(unix)]
    #[test]
    fn once_k3s_is_gone_a_rerun_finishes_the_host_files_alone() {
        golden(
            "uninstall-linux-after-k3s",
            &plan(
                host(K3s::Server { present: false }, true),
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
                host(K3s::Elsewhere, true),
                Options::default(),
                &settings(None, None),
            ),
        );
    }

    #[cfg(unix)]
    #[test]
    fn on_a_joined_host_it_removes_k3s_s_agent_join_s_files_and_firewall_rules_and_no_release() {
        let planned = plan(
            host(K3s::Agent { present: true }, true),
            Options::default(),
            &ours(),
        );
        golden("uninstall-joined", &planned);
        let kept = Options {
            keep_k3s: true,
            ..Options::default()
        };
        assert_eq!(
            plan(host(K3s::Agent { present: true }, true), kept, &ours()),
            Plan::default()
        );
    }

    #[test]
    fn on_windows_it_removes_the_release_and_its_leftovers_and_keeps_rancher_desktop() {
        let windows = ThisHost {
            os: Os::Windows,
            k3s: K3s::Elsewhere,
            panic_unit: false,
            timesyncd: false,
            registry_ca: false,
        };
        let rancher = settings(None, Some(RANCHER_DESKTOP_CONTEXT));
        let steps = plan(windows, Options::default(), &rancher).0;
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
        let said = kept(windows, Options::default(), &rancher, false);
        assert!(
            said.contains("Rancher Desktop and its Kubernetes, which Reset Kubernetes"),
            "{said}"
        );
    }

    #[test]
    fn it_says_what_stays_and_that_kept_keys_keep_working_after_a_reinstall() {
        let elsewhere = host(K3s::Elsewhere, false);
        let said = kept(elsewhere, Options::default(), &settings(None, None), true);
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
        let said = kept(elsewhere, removed, &settings(None, None), false);
        assert!(!said.contains("models' volume"), "{said}");
        assert!(!said.contains("Users and keys"), "{said}");
        let said = kept(host(SERVER, false), Options::default(), &ours(), false);
        assert!(
            said.contains("K3s's uninstall deleted the models, the Users and keys"),
            "{said}"
        );
        assert!(
            said.contains("l8s deleted the registry's CA, and its key"),
            "{said}"
        );
        let kept_k3s = Options {
            keep_k3s: true,
            ..Options::default()
        };
        let said = kept(host(SERVER, false), kept_k3s, &ours(), false);
        assert!(said.contains("K3s, as --keep-k3s asks"), "{said}");
        let said = kept(
            host(K3s::Agent { present: false }, false),
            Options::default(),
            &ours(),
            false,
        );
        assert!(
            said.contains("removed K3s's agent from this host"),
            "{said}"
        );
    }

    #[test]
    fn a_kubelet_that_checks_the_kernel_s_settings_is_found_by_its_command_line() {
        let proc = std::env::temp_dir().join(format!("l8s-proc-{}", std::process::id()));
        let process = |pid: &str, args: &[&str]| {
            let dir = proc.join(pid);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("cmdline"), args.join("\0") + "\0").unwrap();
        };
        process("1", &["/sbin/init"]);
        process(
            "812",
            &["/usr/bin/kubelet", "--protect-kernel-defaults=false"],
        );
        fs::create_dir_all(proc.join("self")).unwrap();
        assert_eq!(checking_kubelet(&proc), None);
        process(
            "4242",
            &[
                "/var/lib/rancher/rke2/bin/kubelet",
                "--protect-kernel-defaults=true",
            ],
        );
        assert_eq!(
            checking_kubelet(&proc).as_deref(),
            Some("/var/lib/rancher/rke2/bin/kubelet (process 4242)")
        );
        fs::remove_dir_all(&proc).unwrap();
    }

    #[test]
    fn the_firewall_rules_join_added_are_found_by_their_comments() {
        let status = "Status: active\n\n     To                         Action      From\n     --                         ------      ----\n[ 1] 22/tcp                     ALLOW IN    Anywhere\n[ 2] Anywhere on cni0           ALLOW IN    198.18.0.0/16              # K3s pods\n[ 3] Anywhere on flannel-wg     ALLOW IN    198.19.0.0/17              # K3s services\n[ 4] 51820/udp                  ALLOW IN    192.168.1.0/24             # K3s WireGuard\n[ 5] 8080                       ALLOW IN    Anywhere                   # my web server\n[10] 5001,6443/tcp              ALLOW IN    192.168.1.0/24             # K3s embedded registry\n";
        assert_eq!(join_rules(status), [2, 3, 4, 10]);
    }
}
