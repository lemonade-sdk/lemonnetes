//! Where l8s finds the cluster and the install: flags, then `L8S_*` variables, then its
//! `config.json`, then the defaults.

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use aws_lc_rs::digest::{SHA256, digest};
use etcetera::BaseStrategy;
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Client, Config};
use serde::{Deserialize, Serialize};

use crate::plan::write_private;

pub const NAMESPACE: &str = "lemonade";
pub const RELEASE: &str = "lemonade";
pub const OPERATORS: &str = "l8s:operators";
/// The chart a released l8s installs by default, at the release's own version.
pub const RELEASED_CHART: &str = "oci://ghcr.io/lemonade-sdk/charts/lemonnetes";
/// The release this l8s was built for; none for a development build.
pub const RELEASE_VERSION: Option<&str> = option_env!("L8S_VERSION");

/// The chart to install or upgrade with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chart {
    pub reference: String,
    pub version: Option<String>,
    /// Named with `--chart`, `L8S_CHART`, or in config.json, so config.json keeps it.
    pub named: bool,
}

/// `config.json` in l8s's directory, which `l8s install` writes.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct File {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kubeconfig: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// That `l8s install` created this host's K3s server, so it may set it up again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub k3s: Option<K3sOrigin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chart: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chart_version: Option<String>,
    #[serde(rename = "as", skip_serializing_if = "Option::is_none")]
    pub as_user: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub as_groups: Vec<String>,
    /// The days the K3s server l8s install set up keeps its API server's audit log.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audit_days: Option<u32>,
}

/// How the K3s server `l8s install` set up on this host came to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum K3sOrigin {
    /// `l8s install` installed it, so `l8s uninstall` removes it.
    Created,
}

impl File {
    pub fn read(path: &Path) -> Result<Self, String> {
        match fs::read(path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| {
                    format!(
                        "{}: {e}; if an earlier l8s wrote it, delete that setting, or the file, and run l8s again",
                        path.display()
                    )
                })
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn write(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_private(path, (json + "\n").as_bytes())
    }
}

/// l8s's own directories: XDG's on Linux and macOS, `%LOCALAPPDATA%` on Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    pub config: PathBuf,
    pub cache: PathBuf,
}

impl Dirs {
    pub fn of_user() -> Result<Self, String> {
        // etcetera looks up the home directory even when XDG's variables name both, which fails
        // for a user without one, such as a uid with no passwd entry.
        let xdg = |name| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|dir| dir.is_absolute())
        };
        if !cfg!(windows)
            && let (Some(config), Some(cache)) = (xdg("XDG_CONFIG_HOME"), xdg("XDG_CACHE_HOME"))
        {
            return Ok(Self {
                config: config.join("l8s"),
                cache: cache.join("l8s"),
            });
        }
        let base = etcetera::choose_base_strategy().map_err(|e| e.to_string())?;
        // Windows's %APPDATA% roams with a domain profile, and l8s's keys and kubeconfig mustn't,
        // so there both are in %LOCALAPPDATA%.
        let config = if cfg!(windows) {
            base.cache_dir()
        } else {
            base.config_dir()
        };
        Ok(Self {
            config: config.join("l8s"),
            cache: base.cache_dir().join("l8s"),
        })
    }

    pub fn file(&self) -> PathBuf {
        self.config.join("config.json")
    }

    /// Refuses the config.json v0.1.0-alpha kept in `appdata`, `%APPDATA%`, on Windows, saying how
    /// to move it where l8s keeps it now.
    pub fn moved(appdata: Option<&OsStr>) -> Result<(), String> {
        match appdata.map(|dir| Path::new(dir).join("l8s").join("config.json")) {
            Some(old) if old.exists() => Err(format!(
                r#"{} is v0.1.0-alpha's, and l8s keeps its settings in %LOCALAPPDATA%\l8s now: New-Item -ItemType Directory -Force "$env:LOCALAPPDATA\l8s" | Out-Null, then Move-Item "$env:APPDATA\l8s\*" "$env:LOCALAPPDATA\l8s" -Force, moves them; then run l8s again"#,
                old.display()
            )),
            _ => Ok(()),
        }
    }
}

/// What the command line or its `L8S_*` variables give.
#[derive(Debug, Default, Clone)]
pub struct Flags {
    pub kubeconfig: Option<PathBuf>,
    pub context: Option<String>,
    pub namespace: Option<String>,
    pub release: Option<String>,
    pub chart: Option<String>,
    pub chart_version: Option<String>,
    pub gateway_url: Option<String>,
    pub ca: Option<PathBuf>,
    pub as_user: Option<String>,
    pub as_groups: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub kubeconfig: Option<PathBuf>,
    pub context: Option<String>,
    pub namespace: String,
    pub release: String,
    pub chart: Option<String>,
    pub chart_version: Option<String>,
    pub gateway_url: Option<String>,
    pub ca: Option<PathBuf>,
    pub helm: PathBuf,
    pub as_user: Option<String>,
    pub as_groups: Vec<String>,
    pub file: File,
    pub dirs: Dirs,
}

impl Settings {
    /// Each setting from `flags`, which clap takes from the command line, then from `L8S_*`
    /// variables, else from `file`, else the default; an empty one counts as unset.
    pub fn resolve(flags: Flags, file: File, dirs: Dirs) -> Self {
        let text = |given: Option<String>, saved: &Option<String>| {
            given.filter(|v| !v.is_empty()).or_else(|| saved.clone())
        };
        let path = |given: Option<PathBuf>, saved: &Option<PathBuf>| {
            given
                .filter(|v| !v.as_os_str().is_empty())
                .or_else(|| saved.clone())
        };
        let as_groups: Vec<String> = flags
            .as_groups
            .into_iter()
            .filter(|g| !g.is_empty())
            .collect();
        Self {
            kubeconfig: path(flags.kubeconfig, &file.kubeconfig),
            context: text(flags.context, &file.context),
            namespace: text(flags.namespace, &file.namespace)
                .unwrap_or_else(|| NAMESPACE.to_owned()),
            release: text(flags.release, &file.release).unwrap_or_else(|| RELEASE.to_owned()),
            chart: text(flags.chart, &file.chart),
            chart_version: text(flags.chart_version, &file.chart_version),
            gateway_url: flags.gateway_url.filter(|v| !v.is_empty()),
            ca: flags.ca.filter(|v| !v.as_os_str().is_empty()),
            helm: crate::cluster::helm::helm_path(&dirs.cache),
            as_user: text(flags.as_user, &file.as_user),
            as_groups: if as_groups.is_empty() {
                file.as_groups.clone()
            } else {
                as_groups
            },
            file,
            dirs,
        }
    }

    /// The chart `--chart`, `L8S_CHART`, or config.json names; otherwise, for a released l8s,
    /// built for `release`, that release's chart. Either is at the version `--version`,
    /// `L8S_CHART_VERSION`, or config.json gives, else the released chart at `release`.
    pub fn chart(&self, release: Option<&str>) -> Result<Chart, String> {
        if let Some(reference) = self.chart.clone() {
            return Ok(Chart {
                reference,
                version: self.chart_version.clone(),
                named: true,
            });
        }
        let release = release.ok_or(
            "this l8s is a development build, with no release's chart to install by default: name the chart with --chart, such as deploy/chart/lemonnetes in a clone of the repository",
        )?;
        Ok(Chart {
            reference: RELEASED_CHART.to_owned(),
            version: Some(
                self.chart_version
                    .clone()
                    .unwrap_or_else(|| release.to_owned()),
            ),
            named: false,
        })
    }

    /// The process's own: its flags and variables, and the user's `config.json`.
    pub fn of_process(flags: Flags) -> Result<Self, String> {
        if cfg!(windows) {
            Dirs::moved(std::env::var_os("APPDATA").as_deref())?;
        }
        let dirs = Dirs::of_user()?;
        let file = File::read(&dirs.file())?;
        let mut settings = Self::resolve(flags, file, dirs);
        if let Some(helm) = std::env::var_os("L8S_HELM").filter(|helm| !helm.is_empty()) {
            settings.helm = PathBuf::from(helm);
        }
        Ok(settings)
    }

    /// A client of the cluster; `impersonate` acts as `as_user` in `as_groups`, as kubectl's
    /// `--as` and `--as-group` do.
    pub async fn client(&self, impersonate: bool) -> Result<Client, String> {
        let config = self.config(impersonate).await?;
        let url = config.cluster_url.clone();
        let client = Client::try_from(config).map_err(|e| e.to_string())?;
        // Anyone may read the version, so this fails only for a cluster that doesn't answer, or
        // answers nothing within 10 s.
        let asked = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            client.apiserver_version(),
        )
        .await;
        let why = match asked {
            Err(_) => Some("no answer in 10 s".to_owned()),
            Ok(Err(e)) if !matches!(e, kube::Error::Api(_)) => {
                let mut why = e.to_string();
                let mut source = std::error::Error::source(&e);
                while let Some(cause) = source {
                    why = format!("{why}: {cause}");
                    source = cause.source();
                }
                Some(why)
            }
            Ok(_) => None,
        };
        if let Some(why) = why {
            return Err(format!(
                "can't reach the cluster at {url} ({why}): start it, as sudo systemctl start k3s starts the K3s l8s installs, or name another with --kubeconfig"
            ));
        }
        Ok(client)
    }

    /// The kubeconfig's settings; `impersonate` sets the user and groups l8s has, and keeps those
    /// the kubeconfig's user sets where l8s has none.
    async fn config(&self, impersonate: bool) -> Result<Config, String> {
        let options = KubeConfigOptions {
            context: self.context.clone(),
            ..KubeConfigOptions::default()
        };
        let mut config = match &self.kubeconfig {
            Some(path) => {
                let kubeconfig =
                    Kubeconfig::read_from(path).map_err(|e| format!("{}: {e}", path.display()))?;
                Config::from_custom_kubeconfig(kubeconfig, &options)
                    .await
                    .map_err(|e| format!("{}: {e}", path.display()))?
            }
            None if self.context.is_some() => Config::from_kubeconfig(&options)
                .await
                .map_err(|e| e.to_string())?,
            None => Config::infer().await.map_err(|_| {
                "no cluster to reach: l8s install sets one up, or name one with --kubeconfig"
                    .to_owned()
            })?,
        };
        // A proxy from HTTPS_PROXY can't reach this host's loopback, where l8s install's K3s answers.
        let host = config.cluster_url.host().unwrap_or_default();
        let loopback = host == "localhost"
            || host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        if loopback {
            config.proxy_url = None;
        }
        // kube waits 30 s by default; a local cluster refuses at once.
        config.connect_timeout = Some(std::time::Duration::from_secs(10));
        if impersonate {
            if let Some(user) = &self.as_user {
                config.auth_info.impersonate = Some(user.clone());
            }
            if !self.as_groups.is_empty() {
                config.auth_info.impersonate_groups = Some(self.as_groups.clone());
            }
            if config.auth_info.impersonate.is_none()
                && let Some(groups) = &config.auth_info.impersonate_groups
            {
                return Err(format!(
                    "--as-group needs --as, the user to act as in {}",
                    groups.join(", ")
                ));
            }
        }
        Ok(config)
    }

    /// The kubeconfig's context l8s uses: `context`, else the kubeconfig's current one.
    /// l8s's directory for the cluster these settings reach, named by the kubeconfig, else
    /// `KUBECONFIG`'s files, and the context and its server, which holds the cluster's saved keys
    /// and gateways' certificates.
    pub fn cluster_dir(&self) -> PathBuf {
        let kubeconfig = self.kubeconfig.as_ref().map_or_else(
            || std::env::var("KUBECONFIG").unwrap_or_default(),
            |path| path.display().to_string(),
        );
        let read = match &self.kubeconfig {
            Some(path) => Kubeconfig::read_from(path),
            None => Kubeconfig::read(),
        }
        .ok();
        let context = self
            .context
            .clone()
            .or_else(|| read.as_ref()?.current_context.clone())
            .unwrap_or_default();
        let server = read
            .as_ref()
            .and_then(|read| {
                let cluster = read
                    .contexts
                    .iter()
                    .find(|c| c.name == context)?
                    .context
                    .as_ref()?
                    .cluster
                    .clone();
                read.clusters
                    .iter()
                    .find(|c| c.name == cluster)?
                    .cluster
                    .as_ref()?
                    .server
                    .clone()
            })
            .unwrap_or_default();
        let named = format!("{kubeconfig}\n{context}\n{server}");
        let id = hex::encode(digest(&SHA256, named.as_bytes()));
        self.dirs.config.join("clusters").join(&id[..16])
    }

    /// Where `l8s key create` saves keys for the install in this cluster and namespace, a file per
    /// person.
    pub fn keys(&self) -> PathBuf {
        self.cluster_dir().join("keys").join(&self.namespace)
    }

    pub fn context_name(&self) -> Option<String> {
        if self.context.is_some() {
            return self.context.clone();
        }
        match &self.kubeconfig {
            Some(path) => Kubeconfig::read_from(path),
            None => Kubeconfig::read(),
        }
        .ok()?
        .current_context
    }

    /// These settings with the cluster they reach pinned, so later commands reach it whichever
    /// context is current then: `kubeconfig`, else the one file `kubeconfig_env`, `KUBECONFIG`,
    /// names, else `~/.kube/config` under `home`, and `context`, else that kubeconfig's current one.
    /// Where `KUBECONFIG` names several files, the context alone pins the cluster, and where the
    /// kubeconfig names no current context, nothing does.
    pub fn pinned(
        &self,
        kubeconfig_env: Option<&OsStr>,
        home: Option<&Path>,
    ) -> Result<Self, String> {
        let kubeconfig = self
            .kubeconfig
            .clone()
            .or_else(|| {
                let listed: Vec<PathBuf> = kubeconfig_env.map_or_else(Vec::new, |paths| {
                    std::env::split_paths(paths)
                        .filter(|path| !path.as_os_str().is_empty())
                        .collect()
                });
                match listed.as_slice() {
                    [] => home.map(|home| home.join(".kube").join("config")),
                    [path] => Some(path.clone()),
                    _ => None,
                }
            })
            .map(std::path::absolute)
            .transpose()
            .map_err(|e| format!("the kubeconfig's path: {e}"))?;
        let found = Self {
            kubeconfig,
            ..self.clone()
        };
        Ok(Self {
            context: found.context_name(),
            ..found
        })
    }

    /// The gateway's name in the cluster, as its certificate names it. Two dots resolve at the
    /// pod's third search domain, cluster.local, and never reach the host's; the full name, with
    /// four, reaches them first at ndots:5, and with a trailing dot fails httpx's TLS check.
    pub fn gateway_host(&self) -> String {
        format!("{}.{}.svc", self.release, self.namespace)
    }

    /// The labels of the release's pods and objects of one `component`, such as `lemonade`.
    pub fn selector(&self, component: &str) -> String {
        format!(
            "app.kubernetes.io/name=l8s,app.kubernetes.io/instance={},app.kubernetes.io/component={component}",
            self.release
        )
    }

    /// Helm's flags for the same cluster and namespace.
    pub fn helm_flags(&self) -> Vec<String> {
        let mut flags = vec!["--namespace".to_owned(), self.namespace.clone()];
        if let Some(path) = &self.kubeconfig {
            flags.extend(["--kubeconfig".to_owned(), path.display().to_string()]);
        }
        if let Some(context) = &self.context {
            flags.extend(["--kube-context".to_owned(), context.clone()]);
        }
        flags
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only Windows has the roaming profile this keeps l8s's keys out of.
    #[cfg(windows)]
    #[test]
    fn windows_keeps_l8s_s_keys_and_config_in_the_local_profile() {
        let dirs = Dirs::of_user().unwrap();
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap();
        assert_eq!(dirs.config, local.join("l8s"));
        let settings = Settings::resolve(Flags::default(), File::default(), dirs);
        assert!(settings.keys().starts_with(local.join("l8s")));
    }

    #[test]
    fn a_kubeconfig_that_names_another_server_under_its_context_keeps_its_keys_apart() {
        let dir = std::env::temp_dir().join(format!("l8s-keys-server-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let kubeconfig = dir.join("kubeconfig");
        let keys = |server: &str| {
            fs::write(
                &kubeconfig,
                format!(
                    "apiVersion: v1\nkind: Config\nclusters: [{{name: c, cluster: {{server: \"{server}\"}}}}]\nusers: [{{name: u, user: {{token: t}}}}]\ncontexts: [{{name: default, context: {{cluster: c, user: u}}}}]\ncurrent-context: default\n"
                ),
            )
            .unwrap();
            Settings::resolve(
                Flags {
                    kubeconfig: Some(kubeconfig.clone()),
                    ..Flags::default()
                },
                File::default(),
                dirs(),
            )
            .keys()
        };
        let (a, b) = (
            keys("https://192.0.2.1:6443"),
            keys("https://192.0.2.2:6443"),
        );
        fs::remove_dir_all(&dir).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn each_cluster_keeps_its_own_saved_keys_whatever_its_namespace() {
        let on = |kubeconfig: &str, context: &str| {
            Settings::resolve(
                Flags {
                    kubeconfig: Some(PathBuf::from(kubeconfig)),
                    context: Some(context.to_owned()),
                    ..Flags::default()
                },
                File::default(),
                dirs(),
            )
            .keys()
        };
        let here = on("/home/alice/.config/l8s/kubeconfig", "default");
        assert!(
            here.starts_with("/home/alice/.config/l8s/clusters"),
            "{}",
            here.display()
        );
        assert!(here.ends_with("keys/lemonade"), "{}", here.display());
        assert_eq!(here, on("/home/alice/.config/l8s/kubeconfig", "default"));
        assert_ne!(here, on("/home/alice/kind.yaml", "default"));
        assert_ne!(here, on("/home/alice/.config/l8s/kubeconfig", "kind-other"));
    }

    fn dirs() -> Dirs {
        Dirs {
            config: PathBuf::from("/home/alice/.config/l8s"),
            cache: PathBuf::from("/home/alice/.cache/l8s"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_cluster_that_takes_the_request_but_never_answers_is_named_within_seconds() {
        // An API server, or a proxy before it, that finishes TLS, then never answers.
        let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let tls = rustls::ServerConfig::builder_with_provider(
            rustls::crypto::aws_lc_rs::default_provider().into(),
        )
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![made.cert.der().clone()],
            rustls_pki_types::PrivateKeyDer::Pkcs8(made.signing_key.serialize_der().into()),
        )
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let silent = tokio::spawn(async move {
            let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(tls));
            let mut held = Vec::new();
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                if let Ok(stream) = acceptor.accept(tcp).await {
                    held.push(stream);
                }
            }
        });
        let dir = std::env::temp_dir().join(format!("l8s-silent-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let kubeconfig = dir.join("kubeconfig");
        fs::write(
            &kubeconfig,
            format!(
                "apiVersion: v1\nkind: Config\nclusters:\n- cluster:\n    server: https://127.0.0.1:{port}\n    insecure-skip-tls-verify: true\n  name: silent\ncontexts:\n- context:\n    cluster: silent\n    user: silent\n  name: silent\ncurrent-context: silent\nusers:\n- name: silent\n  user: {{}}\n"
            ),
        )
        .unwrap();
        let settings = Settings::resolve(
            Flags {
                kubeconfig: Some(kubeconfig),
                ..Flags::default()
            },
            File::default(),
            dirs(),
        );
        let reached =
            tokio::time::timeout(std::time::Duration::from_secs(30), settings.client(false)).await;
        silent.abort();
        fs::remove_dir_all(&dir).unwrap();
        let Ok(Err(refused)) = reached else {
            panic!("reached it, or still waiting after 30 s");
        };
        assert!(
            refused.starts_with("can't reach the cluster at"),
            "{refused}"
        );
    }

    #[test]
    fn a_config_json_with_a_setting_l8s_no_longer_reads_says_how_to_go_on() {
        let dir = std::env::temp_dir().join(format!("l8s-old-config-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(
            &path,
            r#"{"namespace": "lemonade", "helm": "/usr/local/bin/helm"}"#,
        )
        .unwrap();
        let refused = File::read(&path).unwrap_err();
        fs::remove_dir_all(&dir).unwrap();
        assert!(refused.contains("unknown field `helm`"), "{refused}");
        assert!(
            refused.ends_with(
                "; if an earlier l8s wrote it, delete that setting, or the file, and run l8s again"
            ),
            "{refused}"
        );
    }

    #[test]
    fn a_v0_1_0_alpha_config_json_in_appdata_is_refused_with_how_to_move_it() {
        let appdata = std::env::temp_dir().join(format!("l8s-appdata-{}", std::process::id()));
        let _ = fs::remove_dir_all(&appdata);
        assert_eq!(Dirs::moved(Some(appdata.as_os_str())), Ok(()));
        fs::create_dir_all(appdata.join("l8s")).unwrap();
        fs::write(appdata.join("l8s/config.json"), "{}").unwrap();
        let refused = Dirs::moved(Some(appdata.as_os_str())).unwrap_err();
        fs::remove_dir_all(&appdata).unwrap();
        assert!(
            refused.contains(r#"New-Item -ItemType Directory -Force "$env:LOCALAPPDATA\l8s" | Out-Null, then Move-Item "$env:APPDATA\l8s\*" "$env:LOCALAPPDATA\l8s" -Force"#),
            "{refused}"
        );
        assert_eq!(Dirs::moved(None), Ok(()));
    }

    #[test]
    fn an_install_pins_its_kubeconfig_and_context() {
        let dir = std::env::temp_dir().join(format!("l8s-pinned-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let kubeconfig = dir.join("config");
        let write = |current: &str| {
            fs::write(
                &kubeconfig,
                format!("apiVersion: v1\nkind: Config\nclusters: []\nusers: []\ncontexts: [{{name: a, context: {{cluster: c, user: u}}}}, {{name: b, context: {{cluster: c, user: u}}}}]\n{current}"),
            )
            .unwrap();
        };
        write("current-context: a\n");
        let settings = Settings::resolve(Flags::default(), File::default(), dirs());
        let from_env = settings.pinned(Some(kubeconfig.as_os_str()), None).unwrap();
        assert_eq!(from_env.kubeconfig.as_deref(), Some(kubeconfig.as_path()));
        assert_eq!(from_env.context.as_deref(), Some("a"));
        fs::create_dir_all(dir.join("home/.kube")).unwrap();
        fs::copy(&kubeconfig, dir.join("home/.kube/config")).unwrap();
        let from_home = settings.pinned(None, Some(&dir.join("home"))).unwrap();
        assert_eq!(
            from_home.kubeconfig,
            Some(dir.join("home").join(".kube").join("config"))
        );
        let named = Settings {
            context: Some("b".to_owned()),
            ..settings.clone()
        }
        .pinned(Some(kubeconfig.as_os_str()), None)
        .unwrap();
        assert_eq!(named.context.as_deref(), Some("b"));
        write("");
        let none = settings.pinned(Some(kubeconfig.as_os_str()), None).unwrap();
        assert_eq!(none.context, None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apps_reach_the_gateway_as_release_namespace_svc_never_by_the_full_name() {
        let file = File {
            namespace: Some("ai".to_owned()),
            release: Some("team".to_owned()),
            ..File::default()
        };
        let settings = Settings::resolve(Flags::default(), file, dirs());
        assert_eq!(settings.gateway_host(), "team.ai.svc");
        assert_eq!(
            crate::cmd::status::gateway_url(&settings.gateway_host(), 13308),
            "https://team.ai.svc:13308/v1"
        );
    }

    #[test]
    fn flags_and_variables_override_config_json_which_overrides_the_defaults() {
        let file = File {
            namespace: Some("ai".to_owned()),
            release: Some("team".to_owned()),
            as_user: Some("alice".to_owned()),
            as_groups: vec![OPERATORS.to_owned()],
            ..File::default()
        };
        let saved = Settings::resolve(Flags::default(), file.clone(), dirs());
        assert_eq!(
            (saved.namespace.as_str(), saved.release.as_str()),
            ("ai", "team")
        );
        assert_eq!(saved.as_groups, [OPERATORS]);
        let given = Flags {
            namespace: Some("ai".to_owned()),
            as_groups: vec!["ops".to_owned()],
            ..Flags::default()
        };
        let overridden = Settings::resolve(given, file, dirs());
        assert_eq!(overridden.namespace, "ai");
        assert_eq!(overridden.release, "team");
        assert_eq!(overridden.as_groups, ["ops"]);
        let defaults = Settings::resolve(Flags::default(), File::default(), dirs());
        assert_eq!(
            (defaults.namespace.as_str(), defaults.release.as_str()),
            (NAMESPACE, RELEASE)
        );
        assert_eq!(
            defaults.helm,
            crate::cluster::helm::helm_path(&defaults.dirs.cache)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_kubeconfig_s_own_impersonation_stays_unless_l8s_sets_one() {
        let dir = std::env::temp_dir().join(format!("l8s-config-as-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let kubeconfig = dir.join("kubeconfig");
        fs::write(
            &kubeconfig,
            "apiVersion: v1\nkind: Config\nclusters: [{name: c, cluster: {server: \"https://127.0.0.1:1\"}}]\nusers: [{name: u, user: {token: t, as: bob, as-groups: [l8s:operators]}}]\ncontexts: [{name: x, context: {cluster: c, user: u}}]\ncurrent-context: x\n",
        )
        .unwrap();
        let with = |as_user: Option<&str>, as_groups: &[&str]| {
            Settings::resolve(
                Flags {
                    kubeconfig: Some(kubeconfig.clone()),
                    as_user: as_user.map(str::to_owned),
                    as_groups: as_groups.iter().map(|g| (*g).to_owned()).collect(),
                    ..Flags::default()
                },
                File::default(),
                dirs(),
            )
        };
        let kept = with(None, &[]).config(true).await.unwrap().auth_info;
        assert_eq!(kept.impersonate.as_deref(), Some("bob"));
        assert_eq!(kept.impersonate_groups, Some(vec![OPERATORS.to_owned()]));
        let set = with(Some("alice"), &["ops"])
            .config(true)
            .await
            .unwrap()
            .auth_info;
        assert_eq!(set.impersonate.as_deref(), Some("alice"));
        assert_eq!(set.impersonate_groups, Some(vec!["ops".to_owned()]));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_context_is_the_one_given_else_the_kubeconfig_s_current_one() {
        let dir = std::env::temp_dir().join(format!("l8s-config-context-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let kubeconfig = dir.join("kubeconfig");
        fs::write(
            &kubeconfig,
            "apiVersion: v1\nkind: Config\nclusters: [{name: c, cluster: {server: \"https://127.0.0.1:1\"}}]\nusers: [{name: u, user: {token: t}}]\ncontexts: [{name: rancher-desktop, context: {cluster: c, user: u}}, {name: x, context: {cluster: c, user: u}}]\ncurrent-context: rancher-desktop\n",
        )
        .unwrap();
        let with = |context: Option<&str>| {
            Settings::resolve(
                Flags {
                    kubeconfig: Some(kubeconfig.clone()),
                    context: context.map(str::to_owned),
                    ..Flags::default()
                },
                File::default(),
                dirs(),
            )
            .context_name()
        };
        assert_eq!(with(None).as_deref(), Some("rancher-desktop"));
        assert_eq!(with(Some("x")).as_deref(), Some("x"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_empty_variable_counts_as_unset() {
        let file = File {
            namespace: Some("ai".to_owned()),
            as_user: Some("alice".to_owned()),
            ..File::default()
        };
        let empty = Flags {
            namespace: Some(String::new()),
            kubeconfig: Some(PathBuf::new()),
            as_user: Some(String::new()),
            as_groups: vec![String::new()],
            ..Flags::default()
        };
        let settings = Settings::resolve(empty, file, dirs());
        assert_eq!(settings.namespace, "ai");
        assert_eq!(settings.kubeconfig, None);
        assert_eq!(settings.as_user.as_deref(), Some("alice"));
        assert_eq!(settings.as_groups, Vec::<String>::new());
    }
}
