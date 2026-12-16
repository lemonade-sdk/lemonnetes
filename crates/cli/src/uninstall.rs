//! `l8s uninstall`: the release and what it leaves in the cluster, then, where l8s installed K3s on
//! this host, the files it wrote here and K3s itself. Each step finds its work done, or does it, so
//! a run that stopped partway finishes when run again.

use std::fmt::Debug;
use std::io::IsTerminal;
use std::path::Path;
use std::time::Duration;

use k8s_openapi::NamespaceResourceScope;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{
    ConfigMap, Namespace, Node, PersistentVolumeClaim, Pod, Secret, ServiceAccount,
};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use k8s_openapi::api::rbac::v1::{Role, RoleBinding};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kube::api::{DeleteParams, ListParams};
use kube::{Api, Client, Resource};
use serde::de::DeserializeOwned;

use crate::config::Settings;
use crate::install::{
    KUBELET_SYSCTLS_FILE, NO_PANIC_REBOOT, NO_PANIC_REBOOT_UNIT, Os, RANCHER_DESKTOP_CONTEXT, helm,
    panic_unit_here,
};
use crate::plan::{Kube, Plan, Run, Step};

const K3S_UNINSTALL: &str = "/usr/local/bin/k3s-uninstall.sh";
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

/// What `l8s uninstall` finds on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThisHost {
    pub os: Os,
    /// l8s installed K3s here, as config.json's kubeconfig, l8s's copy of K3s's, says.
    pub k3s_ours: bool,
    /// K3s's uninstall script is here, so K3s is too.
    pub k3s_present: bool,
    /// The unit from `--no-panic-reboot` is here.
    pub panic_unit: bool,
}

impl ThisHost {
    pub fn this(settings: &Settings) -> Self {
        let os = Os::this();
        Self {
            os,
            k3s_ours: os == Os::Linux
                && settings.file.kubeconfig.as_deref()
                    == Some(settings.dirs.config.join("kubeconfig").as_path()),
            k3s_present: Path::new(K3S_UNINSTALL).exists(),
            panic_unit: os == Os::Linux && panic_unit_here(),
        }
    }
}

/// The plan for `options` on `here`: the release and its leftovers, unless K3s, which l8s
/// installed, has gone already, with all that ran on it; then, to remove a K3s l8s installed, the
/// files it wrote for K3s's kubelet, the kernel's settings back to their defaults, and K3s.
pub fn plan(here: ThisHost, options: Options, settings: &Settings) -> Plan {
    let namespace = &settings.namespace;
    let release = &settings.release;
    let mut steps = Vec::new();
    if !here.k3s_ours || here.k3s_present {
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
        if here.k3s_ours && options.keep_k3s {
            steps.push(Step::Helm(helm(
                settings,
                ["uninstall", "amd-gpu", "--ignore-not-found"],
                "kube-system",
            )));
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
    if here.os == Os::Linux && here.k3s_ours && !options.keep_k3s {
        steps.push(Step::Run(Run::root(["rm", "-f", KUBELET_SYSCTLS_FILE])));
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
        steps.extend([
            // The three the kubelet changed from the kernel's defaults, then the distribution's own.
            Step::Run(Run::root([
                "sysctl",
                "-w",
                "kernel.panic=0",
                "kernel.panic_on_oops=0",
                "vm.overcommit_memory=0",
            ])),
            Step::Run(Run::root(["sysctl", "--system"])),
        ]);
        if here.k3s_present {
            steps.push(Step::Run(Run::root([K3S_UNINSTALL])));
        }
    }
    Plan(steps)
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
        let cluster = !here.k3s_ours || here.k3s_present;
        let joined = if cluster && here.k3s_ours {
            let client = settings.client(false).await?;
            Api::<Node>::all(client)
                .list(&ListParams::default())
                .await
                .map_err(|e| format!("listing the cluster's Nodes: {e}"))?
                .items
                .len()
                .saturating_sub(1)
        } else {
            0
        };
        plan.run(settings).await?;
        let sandbox = if cluster && (!here.k3s_ours || self.keep_k3s) {
            Api::<Namespace>::all(settings.client(false).await?)
                .get_opt(AGENT_SANDBOX)
                .await
                .map_err(|e| format!("reading Namespace {AGENT_SANDBOX}: {e}"))?
                .is_some()
        } else {
            false
        };
        eprintln!("{}", kept(here, *self, settings, joined, sandbox));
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

/// What stays after `options` ran on `here`: `joined` other hosts, and agent-sandbox, if `sandbox`.
pub fn kept(
    here: ThisHost,
    options: Options,
    settings: &Settings,
    joined: usize,
    sandbox: bool,
) -> String {
    let namespace = &settings.namespace;
    let release = &settings.release;
    let mut lines = vec![format!("l8s: uninstalled {release}.")];
    let k3s_gone = here.k3s_ours && !options.keep_k3s;
    if k3s_gone {
        lines.push(
            "l8s: K3s's uninstall deleted the models, the Users and keys, and the gateway's certificate, with all K3s stored."
                .to_owned(),
        );
    } else {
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
        if here.k3s_ours {
            kept.push(
                "K3s, as --keep-k3s asks, with the kernel settings and files l8s wrote for its kubelet; l8s uninstall without --keep-k3s removes them"
                    .to_owned(),
            );
        } else if here.os == Os::Windows
            && settings.context.as_deref() == Some(RANCHER_DESKTOP_CONTEXT)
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
    }
    if joined > 0 {
        lines.push(format!(
            "l8s: {joined} other host{} joined this cluster: on each, run sudo k3s-agent-uninstall.sh, then the lines that remove its kernel settings, as lemonade-on-kubernetes.md's Uninstall says.",
            if joined == 1 { "" } else { "s" }
        ));
    }
    lines.join("\n")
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

    fn linux(panic_unit: bool) -> ThisHost {
        ThisHost {
            os: Os::Linux,
            k3s_ours: true,
            k3s_present: true,
            panic_unit,
        }
    }

    // Only Linux builds a Linux plan; elsewhere its paths take that OS's separators.
    #[cfg(unix)]
    #[test]
    fn on_k3s_l8s_installed_it_removes_the_release_its_leftovers_the_kubelet_s_files_and_k3s() {
        golden(
            "uninstall-linux",
            &plan(linux(true), Options::default(), &ours()),
        );
    }

    #[cfg(unix)]
    #[test]
    fn keeping_k3s_it_removes_the_device_plugin_and_no_host_file_and_with_both_removals_the_namespace()
     {
        let options = Options {
            remove_models: true,
            keep_k3s: true,
            keys: Keys::Remove,
        };
        golden(
            "uninstall-linux-keep-k3s-remove-all",
            &plan(linux(false), options, &ours()),
        );
    }

    #[cfg(unix)]
    #[test]
    fn once_k3s_is_gone_a_rerun_finishes_the_host_files_alone() {
        let gone = ThisHost {
            k3s_present: false,
            ..linux(true)
        };
        golden(
            "uninstall-linux-after-k3s",
            &plan(gone, Options::default(), &ours()),
        );
    }

    #[cfg(unix)]
    #[test]
    fn on_a_cluster_l8s_didn_t_install_it_removes_the_release_and_its_leftovers_alone() {
        let elsewhere = ThisHost {
            k3s_ours: false,
            ..linux(true)
        };
        golden(
            "uninstall-no-k3s",
            &plan(elsewhere, Options::default(), &settings(None, None)),
        );
    }

    #[test]
    fn on_windows_it_removes_the_release_and_its_leftovers_and_keeps_rancher_desktop() {
        let windows = ThisHost {
            os: Os::Windows,
            k3s_ours: false,
            k3s_present: false,
            panic_unit: false,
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
        let said = kept(windows, Options::default(), &rancher, 0, false);
        assert!(
            said.contains("Rancher Desktop and its Kubernetes, which Reset Kubernetes"),
            "{said}"
        );
    }

    #[test]
    fn it_says_what_stays_and_that_kept_keys_keep_working_after_a_reinstall() {
        let elsewhere = ThisHost {
            k3s_ours: false,
            ..linux(false)
        };
        let said = kept(
            elsewhere,
            Options::default(),
            &settings(None, None),
            0,
            true,
        );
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
            keep_k3s: false,
            keys: Keys::RemoveUnasked,
        };
        let said = kept(elsewhere, removed, &settings(None, None), 0, false);
        assert!(!said.contains("models' volume"), "{said}");
        assert!(!said.contains("Users and keys"), "{said}");
        let said = kept(linux(false), Options::default(), &ours(), 2, false);
        assert!(
            said.contains("K3s's uninstall deleted the models, the Users and keys"),
            "{said}"
        );
        assert!(said.contains("2 other hosts joined this cluster"), "{said}");
        let kept_k3s = Options {
            keep_k3s: true,
            ..Options::default()
        };
        let said = kept(linux(false), kept_k3s, &ours(), 1, false);
        assert!(said.contains("K3s, as --keep-k3s asks"), "{said}");
        assert!(said.contains("1 other host joined this cluster"), "{said}");
    }
}
