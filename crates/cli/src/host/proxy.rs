//! The proxy this host reaches the internet through, which K3s's installer and the chart's Jobs
//! take, its password kept out of plans and values.

use std::net::{IpAddr, ToSocketAddrs};
use std::path::PathBuf;

use serde_json::json;

use crate::host::k3s::root_file;
use crate::plan::{Input, Kube, Step};

/// Where K3s's installer reads the proxy from, and so K3s and its containerd, as K3s's docs say.
pub const K3S_PROXY_ENV: &str = "/etc/rancher/k3s/l8s-proxy.env";
/// The Secret holding a proxy's URL with its password, which the chart's Jobs read.
pub const PROXY_SECRET: &str = "l8s-proxy";
/// What a host running K3s always reaches directly: itself; the private ranges, which hold the LAN
/// and other hosts, as K3s's docs advise; l8s's pod and Service networks; and Services by name.
const DIRECT: [&str; 9] = [
    "localhost",
    "127.0.0.0/8",
    "::1",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "198.18.0.0/15",
    ".svc",
    ".cluster.local",
];
/// The proxy a host reaches the internet through, from its shell's `HTTPS_PROXY`, `HTTP_PROXY`, and
/// `NO_PROXY`, or their lowercase names, as curl and Helm read them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    pub https: String,
    pub http: Option<String>,
    pub no: Vec<String>,
    /// What `https`'s host resolves to, which the chart's Jobs may reach.
    pub addresses: Vec<IpAddr>,
}

impl Proxy {
    /// This shell's proxy, if `HTTPS_PROXY` names one.
    pub fn from_env() -> Option<Self> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    /// The proxy `env` gives, if its `HTTPS_PROXY` names one, with its host's addresses.
    pub fn from_vars(env: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let var = |name: &str| {
            [name.to_owned(), name.to_lowercase()]
                .iter()
                .find_map(|name| env(name).filter(|value| !value.is_empty()))
        };
        // curl and Go read a proxy without a scheme as http://, and its user information is found only after one.
        let url = |name: &str| {
            var(name).map(|value| {
                if value.contains("://") {
                    value
                } else {
                    format!("http://{value}")
                }
            })
        };
        let https = url("HTTPS_PROXY")?;
        let authority = https
            .split_once("://")
            .map_or(https.as_str(), |(_, rest)| rest);
        let authority = authority.split('/').next().unwrap_or_default();
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        let addresses = (host, 0)
            .to_socket_addrs()
            .or_else(|_| host.to_socket_addrs())
            .map_or_else(
                |_| Vec::new(),
                |found| found.map(|address| address.ip()).collect(),
            );
        Some(Self {
            addresses,
            https,
            http: url("HTTP_PROXY"),
            no: var("NO_PROXY")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(str::to_owned)
                .collect(),
        })
    }

    /// `NO_PROXY`: `DIRECT`, then `direct`, such as the registry's host, then the shell's own.
    pub fn no_proxy(&self, direct: &[&str]) -> String {
        let mut entries: Vec<&str> = Vec::new();
        for entry in DIRECT
            .iter()
            .chain(direct)
            .copied()
            .chain(self.no.iter().map(String::as_str))
        {
            if !entries.contains(&entry) {
                entries.push(entry);
            }
        }
        entries.join(",")
    }

    /// The chart's `proxy` values, for its download and build Jobs, in `path`, a file only you may
    /// read.
    /// A URL that carries a user, a password, or a token in its place names the Secret
    /// `PROXY_SECRET`, which holds it, and the proxy without them.
    pub fn chart_values(&self, path: PathBuf) -> Step {
        let (https, secret) = match without_credentials(&self.https) {
            Some(bare) => (bare, PROXY_SECRET),
            None => (self.https.clone(), ""),
        };
        let text = json!({"proxy": {
            "https": https,
            "existingSecret": secret,
            "noProxy": self.no,
            "cidrs": self.addresses.iter().map(|address| match address {
                IpAddr::V4(_) => format!("{address}/32"),
                IpAddr::V6(_) => format!("{address}/128"),
            }).collect::<Vec<_>>(),
        }})
        .to_string();
        Step::Private {
            path,
            shown: text.clone(),
            text,
        }
    }

    /// The Secret `PROXY_SECRET` in `namespace`, holding the URL, if it carries a password.
    pub fn secret(&self, namespace: &str) -> Option<Step> {
        without_credentials(&self.https)?;
        Some(Step::Kube(Kube::ProxySecret {
            namespace: namespace.to_owned(),
            name: PROXY_SECRET.to_owned(),
            url: Input::Bytes {
                bytes: self.https.clone().into_bytes(),
                shown: "the proxy's URL".to_owned(),
            },
        }))
    }

    /// Root writes the proxy for K3s's installer to pass to K3s, with `direct` reached directly too.
    pub fn k3s_env(&self, direct: &[&str]) -> Step {
        let quoted = |value: &str| format!("'{}'", value.replace('\'', r"'\''"));
        let mut lines = vec![("HTTPS_PROXY", self.https.as_str())];
        if let Some(http) = &self.http {
            lines.push(("HTTP_PROXY", http));
        }
        let no = self.no_proxy(direct);
        lines.push(("NO_PROXY", &no));
        let text = lines
            .iter()
            .map(|(name, value)| format!("{name}={}\n", quoted(value)))
            .collect::<Vec<_>>()
            .concat();
        let shown = lines
            .iter()
            .map(|(name, value)| match *name {
                "NO_PROXY" => format!("{name}={value}"),
                _ => format!("{name}={}", redacted(value)),
            })
            .collect::<Vec<_>>()
            .join(", ");
        root_file(
            K3S_PROXY_ENV,
            "0600",
            text,
            format!("the proxy for K3s: {shown}"),
        )
    }
}

/// `url` without its user information, a user and password or a token, if it carries any.
pub fn without_credentials(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (_, host) = authority.rsplit_once('@')?;
    Some(format!("{scheme}://{host}{path}"))
}

/// `url` with any user information in it replaced, for a plan to print.
pub fn redacted(url: &str) -> String {
    without_credentials(url)
        .map_or_else(|| url.to_owned(), |bare| bare.replacen("://", "://***@", 1))
}
