//! `l8s node token` and `l8s join`: a new Linux host joins the K3s server's cluster as a K3s agent,
//! with K3s's own token, bundled with what the host needs from the server before K3s starts.

use std::collections::BTreeMap;
use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use aws_lc_rs::digest::{SHA256, digest};
use k8s_openapi::jiff::{SignedDuration, Span, SpanRelativeTo};
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;
use serde::{Deserialize, Serialize};
use x509_cert::der::Decode;

use crate::config::Settings;
use crate::install::{K3S_PID_CAP, Os, check_ptrace_scope, k3s_steps, render_gid};
use crate::plan::{Input, Plan, Run, Step};

/// Where every host keeps the registry's configuration and CA, as several-hosts.md step 2 writes
/// them on the K3s server.
const REGISTRIES: &str = "/etc/rancher/k3s/registries.yaml";
const REGISTRY_CA: &str = "/etc/rancher/k3s/l8s-registry-ca.crt";
/// K3s's token, which the agent reads at every start, so it stays.
const TOKEN_FILE: &str = "/etc/rancher/k3s/join-token";
const K3S_DATA: &str = "/var/lib/rancher/k3s";
const K3S_BINARY: &str = "/usr/local/bin/k3s";
const TIMESYNCD: &str = "/etc/systemd/timesyncd.conf.d/l8s.conf";
const UFW: &str = "/etc/ufw/ufw.conf";
/// K3s's default pod and service ranges, which ufw must let in, as K3s's requirements say.
const K3S_RANGES: [(&str, &str); 2] = [
    ("10.42.0.0/16", "K3s pods"),
    ("10.43.0.0/16", "K3s services"),
];
/// How long K3s's install script may take to download K3s and start its agent, which the script
/// waits for, and which keeps trying a server it can't reach or a token it's refused.
const JOIN_DEADLINE: Duration = Duration::from_mins(10);

/// What `l8s node token` prints and `l8s join` reads, as one line of JSON.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JoinToken {
    /// The registry, as the K3s server's registries.yaml names it, such as
    /// `server.example.lan:30500`; its host serves K3s on port 6443.
    pub registry: String,
    /// The K3s version the server runs, which the new host installs.
    pub k3s: String,
    /// K3s's token: `K10`, the SHA-256 of the cluster's CA, which K3s's agent checks the server
    /// against, then a bootstrap token.
    pub token: String,
    /// The registry's CA, in PEM.
    pub registry_ca: String,
}

impl JoinToken {
    /// The join token in `text`, refusing anything `l8s join` couldn't pass to root as it is.
    pub fn parse(text: &str) -> Result<Self, String> {
        let token: Self = serde_json::from_str(text.trim())
            .map_err(|e| format!("that isn't a join token from l8s node token: {e}"))?;
        registry_host(&token.registry)?;
        check_k3s_version(&token.k3s)?;
        let k3s_token = token
            .token
            .strip_prefix("K10")
            .and_then(|t| t.split_once("::"));
        let well_formed = k3s_token.is_some_and(|(hash, credentials)| {
            hash.len() == 64
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && !credentials.is_empty()
                && credentials
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".:_-".contains(&b))
        });
        if !well_formed {
            return Err(
                "the join token's K3s token isn't one k3s token create makes: K10, the cluster CA's SHA-256, ::, and the token".to_owned(),
            );
        }
        check_ca(token.registry_ca.as_bytes())?;
        Ok(token)
    }
}

/// The host of `registry`, a `host:port`, refusing anything else.
fn registry_host(registry: &str) -> Result<&str, String> {
    let refused =
        || format!("{registry} isn't a registry's host:port, such as server.example.lan:30500");
    let (host, port) = registry.rsplit_once(':').ok_or_else(refused)?;
    let ip6 = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
    let host_ok = match ip6 {
        Some(ip) => !ip.is_empty() && ip.bytes().all(|b| b.is_ascii_hexdigit() || b == b':'),
        None => is_host_name(host),
    };
    if !host_ok || port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(refused());
    }
    Ok(host)
}

/// Whether `text` is a DNS name or IPv4 address, safe as one word in a file or a URL.
fn is_host_name(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(['-', '.'])
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

fn check_k3s_version(version: &str) -> Result<(), String> {
    let k3s = version.starts_with('v')
        && version.contains("+k3s")
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b));
    if k3s {
        Ok(())
    } else {
        Err(format!(
            "{version} isn't a K3s version, such as v1.37.2+k3s1: l8s join joins K3s clusters"
        ))
    }
}

/// Refuses a registry CA that isn't certificates alone.
fn check_ca(pem: &[u8]) -> Result<(), String> {
    if String::from_utf8_lossy(pem).contains("PRIVATE KEY") {
        return Err(format!(
            "the registry's CA holds a private key, which belongs off the cluster: keep only the certificate in {REGISTRY_CA}"
        ));
    }
    let mut certificates = 0;
    for der in CertificateDer::pem_slice_iter(pem) {
        let der = der.map_err(|e| format!("the registry's CA: {e:?}"))?;
        x509_cert::Certificate::from_der(&der).map_err(|e| format!("the registry's CA: {e}"))?;
        certificates += 1;
    }
    if certificates == 0 {
        return Err("the registry's CA holds no certificate".to_owned());
    }
    Ok(())
}

/// A join token's lifetime, such as `30m`: whole seconds, at least one.
pub fn ttl(text: &str) -> Result<SignedDuration, String> {
    let duration = text
        .parse::<Span>()
        .and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours()))
        .map_err(|e| format!("{text}: {e}"))?;
    if duration < SignedDuration::from_secs(1) || duration.subsec_nanos() != 0 {
        return Err(format!(
            "{text}: a join token lasts a whole number of seconds, at least one"
        ));
    }
    Ok(duration)
}

#[derive(Deserialize)]
struct Registries {
    #[serde(default)]
    configs: BTreeMap<String, Option<RegistryConfig>>,
}

#[derive(Deserialize)]
struct RegistryConfig {
    tls: Option<RegistryTls>,
}

#[derive(Deserialize)]
struct RegistryTls {
    ca_file: Option<String>,
}

/// The one registry `registries`, a K3s server's registries.yaml, trusts with `REGISTRY_CA`.
fn registry_of(registries: &str) -> Result<String, String> {
    let parsed: Registries =
        serde_saphyr::from_str(registries).map_err(|e| format!("{REGISTRIES}: {e}"))?;
    let mut ours = parsed.configs.into_iter().filter_map(|(registry, config)| {
        (config?.tls?.ca_file.as_deref() == Some(REGISTRY_CA)).then_some(registry)
    });
    match (ours.next(), ours.next()) {
        (Some(registry), None) => Ok(registry),
        (None, _) => Err(format!(
            "{REGISTRIES} names no registry whose CA is {REGISTRY_CA}: set up the K3s server as several-hosts.md step 2 says"
        )),
        (Some(_), Some(_)) => Err(format!(
            "{REGISTRIES} names several registries whose CA is {REGISTRY_CA}, so l8s can't tell which is the K3s server's"
        )),
    }
}

/// `k3s token create`, as you, on the cluster `settings` reach, for a token that works for `ttl`.
fn token_command(settings: &Settings, ttl: SignedDuration) -> Result<Run, String> {
    if settings.context.is_some() {
        return Err(
            "k3s token create uses the kubeconfig's current context, so run l8s node token without a context".to_owned(),
        );
    }
    let mut argv = vec![
        "k3s".to_owned(),
        "token".to_owned(),
        "create".to_owned(),
        "--ttl".to_owned(),
        format!("{}s", ttl.as_secs()),
        "--description".to_owned(),
        "l8s join".to_owned(),
    ];
    if let Some(path) = &settings.kubeconfig {
        argv.extend(["--kubeconfig".to_owned(), path.display().to_string()]);
    }
    Ok(Run::new(argv))
}

/// On the K3s server, prints a join token that works for `ttl`, or with `dry_run`, how l8s would.
pub async fn node_token(
    settings: &Settings,
    ttl: SignedDuration,
    dry_run: bool,
) -> Result<(), String> {
    if Os::this() != Os::Linux {
        return Err("l8s node token runs on the K3s server, a Linux host".to_owned());
    }
    let read = |path: &str| fs::read_to_string(path).map_err(|e| format!("{path}: {e}"));
    let registry = registry_of(&read(REGISTRIES)?)?;
    let registry_ca = read(REGISTRY_CA)?;
    check_ca(registry_ca.as_bytes())?;
    let k3s = settings
        .client(false)
        .await?
        .apiserver_version()
        .await
        .map_err(|e| format!("reading the cluster's version: {e}"))?
        .git_version;
    check_k3s_version(&k3s)?;
    let create = token_command(settings, ttl)?;
    if dry_run {
        print!("{}", Plan(vec![Step::Run(create)]));
        println!(
            "\nThen l8s prints the join token: K3s's token, with registry {registry}, K3s {k3s}, and the registry's CA, SHA-256 {}.",
            hex::encode(digest(&SHA256, registry_ca.as_bytes()))
        );
        return Ok(());
    }
    let (program, args) = create.argv.split_first().ok_or("no k3s")?;
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}; run l8s node token on the K3s server"))?;
    if !output.status.success() {
        return Err(format!(
            "{create} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let token = JoinToken {
        registry,
        k3s,
        token: String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        registry_ca,
    };
    let line = serde_json::to_string(&token).map_err(|e| e.to_string())?;
    JoinToken::parse(&line)?;
    println!("{line}");
    eprintln!(
        "l8s: this join token works for {ttl:#}. On the new host, save it in a file only you may read, and run l8s join --name <node> --token-file <file>."
    );
    Ok(())
}

/// What `l8s join` depends on about this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewHost {
    pub os: Os,
    /// K3s is already here.
    pub k3s: bool,
    /// ufw is on.
    pub ufw: bool,
}

impl NewHost {
    pub fn this() -> Result<Self, String> {
        let os = Os::this();
        if os == Os::Linux {
            check_ptrace_scope()?;
        }
        Ok(Self {
            os,
            k3s: Path::new(K3S_DATA).exists() || Path::new(K3S_BINARY).exists(),
            ufw: fs::read_to_string(UFW)
                .is_ok_and(|conf| conf.lines().any(|line| line.trim() == "ENABLED=yes")),
        })
    }

    /// Refuses a host `l8s join` doesn't set up, a Node `name` Kubernetes wouldn't take, and a
    /// `time_server` that isn't one host.
    pub fn check(&self, name: &str, time_server: Option<&str>) -> Result<(), String> {
        match self.os {
            Os::Linux => {}
            Os::Windows => {
                return Err("a Windows host can't join yet: K3s's agent runs on Linux, and Windows nodes, with k3s.exe, are issue 82 (https://github.com/lemonade-sdk/lemonnetes/issues/82)".to_owned());
            }
            Os::Other => return Err("l8s join joins a Linux host".to_owned()),
        }
        if self.k3s {
            return Err(format!(
                "K3s is already on this host ({K3S_DATA} or {K3S_BINARY} exists), and l8s join sets up a host without it. To join this host anew, remove K3s first with k3s-agent-uninstall.sh, or k3s-uninstall.sh on a K3s server, which delete its pods and data"
            ));
        }
        let labels_ok = name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
        if name.len() > 253 || !labels_ok {
            return Err(format!(
                "{name} can't name a Node: use lowercase letters, digits, and -, such as host-2"
            ));
        }
        if time_server.is_some_and(|host| !is_host_name(host)) {
            return Err(
                "--time-server takes one time server's DNS name or IPv4 address".to_owned(),
            );
        }
        Ok(())
    }
}

/// The steps that join this host, as `NewHost::check` allows, to the cluster `token` names, as
/// Node `name`, with `time_server`, if any, for its clock.
pub fn plan(
    host: &NewHost,
    token: &JoinToken,
    name: &str,
    time_server: Option<&str>,
    settings: &Settings,
) -> Result<Plan, String> {
    let server = registry_host(&token.registry)?;
    let install = |path: &str, mode: &str, bytes: Vec<u8>, shown: String| {
        let mut run = Run::root(["install", "-D", "-m", mode, "/dev/stdin", path]);
        run.stdin = Some(Input::Bytes { bytes, shown });
        Step::Run(run)
    };
    let registry = &token.registry;
    let mut before = vec![
        install(
            REGISTRY_CA,
            "0644",
            token.registry_ca.clone().into_bytes(),
            format!(
                "the registry's CA, SHA-256 {}",
                hex::encode(digest(&SHA256, token.registry_ca.as_bytes()))
            ),
        ),
        install(
            REGISTRIES,
            "0644",
            format!("mirrors:\n  \"*\":\n  \"{registry}\":\nconfigs:\n  \"{registry}\":\n    tls:\n      ca_file: {REGISTRY_CA}\n").into_bytes(),
            format!("registries.yaml: pull from the other hosts, then from {registry} with that CA"),
        ),
        install(
            TOKEN_FILE,
            "0600",
            token.token.clone().into_bytes(),
            "K3s's token, from the join token".to_owned(),
        ),
    ];
    if let Some(time_server) = time_server {
        before.push(install(
            TIMESYNCD,
            "0644",
            format!("[Time]\nNTP={time_server}\n").into_bytes(),
            format!("timesyncd's NTP={time_server}"),
        ));
        before.push(Step::Run(Run::root([
            "systemctl",
            "restart",
            "systemd-timesyncd",
        ])));
    }
    if host.ufw {
        before.extend(K3S_RANGES.map(|(range, comment)| {
            Step::Run(Run::root([
                "ufw", "allow", "from", range, "to", "any", "comment", comment,
            ]))
        }));
    }
    Ok(Plan(k3s_steps(
        settings,
        &token.k3s,
        before,
        &[
            format!("K3S_URL=https://{server}:6443"),
            format!("K3S_TOKEN_FILE={TOKEN_FILE}"),
            format!("INSTALL_K3S_EXEC=agent --node-name={name} --kubelet-arg={K3S_PID_CAP}"),
        ],
        Some((
            JOIN_DEADLINE,
            "K3s's agent hasn't joined, and keeps trying: sudo journalctl -u k3s-agent says why",
        )),
    )))
}

/// Joins this host as Node `name`, with the join token in `token_file` or on standard input, or
/// with `dry_run`, prints how.
pub async fn join(
    settings: &Settings,
    name: &str,
    token_file: Option<PathBuf>,
    time_server: Option<&str>,
    dry_run: bool,
) -> Result<(), String> {
    let host = NewHost::this()?;
    host.check(name, time_server)?;
    let text = if let Some(path) = token_file {
        fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?
    } else {
        if std::io::stdin().is_terminal() {
            eprintln!("Paste the join token from l8s node token, then press Ctrl-D:");
        }
        std::io::read_to_string(std::io::stdin()).map_err(|e| e.to_string())?
    };
    let token = JoinToken::parse(&text)?;
    let plan = plan(&host, &token, name, time_server, settings)?;
    if dry_run {
        print!("{plan}");
        return Ok(());
    }
    plan.run(settings).await?;
    let groups = render_gid().map_or_else(
        |_| String::new(),
        |gid| format!(", with deviceGroups: [{gid}], its render group"),
    );
    eprintln!(
        "l8s: joined as {name}. On the K3s server, kubectl get nodes lists it; name it in the chart's hosts{groups}."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Dirs, File, Flags};
    use crate::plan::golden;

    const CA: &str = include_str!("../tests/fixtures/gateway.pem");

    fn settings(flags: Flags) -> Settings {
        Settings::resolve(
            flags,
            File::default(),
            Dirs {
                config: PathBuf::from("/home/alice/.config/l8s"),
                cache: PathBuf::from("/home/alice/.cache/l8s"),
            },
        )
    }

    fn token() -> JoinToken {
        JoinToken::parse(
            &serde_json::json!({
                "registry": "server.example.lan:30500",
                "k3s": "v1.37.1+k3s1",
                "token": format!("K10{}::abcdef.0123456789abcdef", "0a".repeat(32)),
                "registryCa": CA,
            })
            .to_string(),
        )
        .unwrap()
    }

    fn linux() -> NewHost {
        NewHost {
            os: Os::Linux,
            k3s: false,
            ufw: false,
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_host_joins_as_an_agent_at_the_server_s_version_with_the_registry_s_files_first() {
        let plan = plan(
            &linux(),
            &token(),
            "host-2",
            None,
            &settings(Flags::default()),
        )
        .unwrap();
        golden("join-linux", &plan);
        assert!(!plan.to_string().contains("abcdef"), "{plan}");
    }

    #[cfg(unix)]
    #[test]
    fn ufw_lets_in_k3s_s_ranges_and_timesyncd_takes_the_time_server_given() {
        let ufw = NewHost {
            ufw: true,
            ..linux()
        };
        let plan = plan(
            &ufw,
            &token(),
            "host-3",
            Some("server.example.lan"),
            &settings(Flags::default()),
        )
        .unwrap();
        golden("join-linux-ufw-time", &plan);
    }

    #[test]
    fn the_registry_s_configuration_is_the_playbook_s_for_the_server_s_registry() {
        let plan = plan(
            &linux(),
            &token(),
            "host-2",
            None,
            &settings(Flags::default()),
        )
        .unwrap();
        let written = plan
            .0
            .iter()
            .find_map(|step| match step {
                Step::Run(Run {
                    argv,
                    stdin: Some(Input::Bytes { bytes, .. }),
                    ..
                }) if argv.last().map(String::as_str) == Some(REGISTRIES) => {
                    Some(String::from_utf8(bytes.clone()).unwrap())
                }
                _ => None,
            })
            .unwrap();
        let playbook = include_str!("../../../docs/playbooks/several-hosts.md")
            .replace('\r', "")
            .replace("$server:30500", "server.example.lan:30500")
            .replace("\n   ", "\n");
        assert!(playbook.contains(&written), "{written}");
        assert_eq!(registry_of(&written).unwrap(), "server.example.lan:30500");
    }

    #[test]
    fn the_server_s_registry_is_the_one_its_registries_yaml_trusts_with_the_ca() {
        let refused = registry_of("mirrors:\n  \"*\":\n").unwrap_err();
        assert!(refused.contains("step 2"), "{refused}");
        let other = "configs:\n  \"a:5000\":\n    tls:\n      ca_file: /etc/ssl/a.crt\n  \"b:30500\":\n    tls:\n      ca_file: /etc/rancher/k3s/l8s-registry-ca.crt\n  \"c:443\":\n";
        assert_eq!(registry_of(other).unwrap(), "b:30500");
    }

    #[test]
    fn windows_and_a_host_with_k3s_are_refused() {
        let windows = NewHost {
            os: Os::Windows,
            ..linux()
        };
        let refused = windows.check("host-2", None).unwrap_err();
        golden("join-windows", &format!("{refused}\n"));
        let k3s = NewHost {
            k3s: true,
            ..linux()
        };
        let refused = k3s.check("host-2", None).unwrap_err();
        assert!(refused.contains("k3s-agent-uninstall.sh"), "{refused}");
    }

    #[test]
    fn what_root_would_take_as_it_is_is_refused() {
        for name in [
            "Host-2",
            "host 2",
            "-host",
            "host_2",
            "",
            "a;b",
            &"a".repeat(64),
        ] {
            assert!(linux().check(name, None).is_err(), "{name}");
        }
        assert_eq!(linux().check("host-2.lab", Some("192.168.1.10")), Ok(()));
        assert!(linux().check("host-2", Some("ntp; reboot")).is_err());
        let with = |field: &str, value: &str| {
            let mut json = serde_json::to_value(token()).unwrap();
            json[field] = serde_json::json!(value);
            JoinToken::parse(&json.to_string())
        };
        assert!(with("registry", "server.example.lan").is_err());
        assert!(with("registry", "server example:30500").is_err());
        assert!(with("registry", "[fd00::1]:30500").is_ok());
        assert!(with("k3s", "v1.37.2").is_err());
        assert!(with("k3s", "v1.37.2+k3s1; reboot").is_err());
        assert!(with("token", "K10abc::def").is_err());
        assert!(with("token", &format!("K10{}::a b", "0a".repeat(32))).is_err());
        assert!(with("registryCa", "not a certificate").is_err());
        let key = format!("{CA}{}", include_str!("../tests/fixtures/gateway.key"));
        assert!(
            with("registryCa", &key)
                .err()
                .unwrap()
                .contains("private key")
        );
        assert!(JoinToken::parse("{\"registry\": \"a:1\", \"extra\": 1}").is_err());
    }

    #[test]
    fn a_token_lasts_whole_seconds_and_k3s_gets_them_in_seconds() {
        assert!(ttl("0s").is_err());
        assert!(ttl("1.5s").is_err());
        let create = token_command(
            &settings(Flags {
                kubeconfig: Some(PathBuf::from("/home/alice/.config/l8s/kubeconfig")),
                ..Flags::default()
            }),
            ttl("30m").unwrap(),
        )
        .unwrap();
        assert_eq!(
            create.to_string(),
            "k3s token create --ttl 1800s --description 'l8s join' --kubeconfig /home/alice/.config/l8s/kubeconfig"
        );
        let context = settings(Flags {
            context: Some("other".to_owned()),
            ..Flags::default()
        });
        assert!(token_command(&context, ttl("30m").unwrap()).is_err());
    }
}
