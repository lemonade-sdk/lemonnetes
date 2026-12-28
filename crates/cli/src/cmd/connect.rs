//! `l8s connect`: lets the apps in a namespace reach the gateway, with the gateway's CA in each new
//! pod, through the chart's `MutatingAdmissionPolicy`, and a key in a Secret.

use std::collections::BTreeMap;

use clap::Args;
use control::KeyHash;
use k8s_openapi::api::admissionregistration::v1::MutatingAdmissionPolicy;
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Service};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use k8s_openapi::jiff::SignedDuration;
use kube::api::{ObjectMeta, Patch, PatchParams, PostParams};
use kube::{Api, Client, ResourceExt};
use pem::{EncodeConfig, LineEnding, Pem};
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;
use serde_json::{Value, json};

use crate::cmd::models::release_values;
use crate::cmd::people::{
    self, Held, ISSUER, Issuer, KeySecret, SECRET_KEY, create_key, holder, tags,
};
use crate::cmd::status::{certified_address, gateway_certificates, gateway_url, service_port};
use crate::config::Settings;
use crate::plan::FIELD_MANAGER;

/// The namespace label the chart's `MutatingAdmissionPolicy` binds to.
const GATEWAY_CA_LABEL: &str = "l8s.lemonade-server.ai/gateway-ca";
/// The `ConfigMap` the policy mounts in each container, at `/etc/l8s-ca-bundle`.
const BUNDLE: &str = "l8s-ca-bundle";
const NETWORK_POLICY: &str = "l8s-gateway";
/// The policy's annotation naming the key whose run opened it to the internet.
const INTERNET_FOR: &str = "l8s.lemonade-server.ai/internet-for-key";
#[derive(Args)]
pub struct Request {
    /// The apps' namespace, made if it's missing.
    #[arg(id = "app_namespace", value_name = "NAMESPACE")]
    pub namespace: String,
    /// The User the key belongs to.
    #[arg(long)]
    pub user: String,
    /// The key's tags, comma-separated, within the User's clearance. None: public.
    #[arg(long, value_delimiter = ',')]
    pub label: Vec<String>,
    /// How long a new key works, such as 8h or 30d, up to the install's maximum.
    #[arg(long, default_value = "30d", value_parser = people::lifetime)]
    pub expires: SignedDuration,
    /// The Secret in the namespace that holds the key, in its field key.
    #[arg(long, default_value = "l8s-key")]
    pub secret: String,
    /// Also let the namespace's pods reach HTTPS sites: port 443 outside private and cluster
    /// addresses. Public keys only.
    #[arg(long)]
    pub internet: bool,
}

impl Request {
    /// Connects the namespace, and returns the variables its apps set, as a container's `env`.
    pub async fn run(&self, settings: &Settings, dry_run: bool) -> Result<String, String> {
        if self.internet && !self.label.is_empty() {
            return Err(format!(
                "--internet would let data at {} leave for the internet, so it takes no --label: connect tagged apps without --internet, and apps that need the internet in another namespace, with a public key",
                tags(&self.label)
            ));
        }
        let own = settings.client(false).await?;
        let issuer = Issuer {
            operator: settings.client(true).await?,
            own: own.clone(),
            namespace: settings.namespace.clone(),
            dry_run,
        };
        let namespace = &self.namespace;
        let (url, ca) = gateway(own.clone(), settings).await?;
        let target = KeySecret {
            namespace: namespace.clone(),
            name: self.secret.clone(),
        };
        // Before the Secret, for `close`: a run that writes a key there after `held` reads it opens
        // the policy after this read.
        let policy = Api::<NetworkPolicy>::namespaced(own.clone(), namespace)
            .get_opt(NETWORK_POLICY)
            .await
            .map_err(|e| format!("reading NetworkPolicy {namespace}/{NETWORK_POLICY}: {e}"))?
            .and_then(|p| p.resource_version());
        let held = issuer.held(&target).await?;
        self.check(settings, &target, &held)?;
        let mut apply = PatchParams::apply(FIELD_MANAGER);
        apply.dry_run = dry_run;
        let namespaces = Api::<Namespace>::all(own);
        let existed = namespaces
            .get_opt(namespace)
            .await
            .map_err(|e| format!("reading Namespace {namespace}: {e}"))?
            .is_some();
        let labeled = Namespace {
            metadata: ObjectMeta {
                name: Some(namespace.clone()),
                labels: Some(BTreeMap::from([
                    (
                        "pod-security.kubernetes.io/enforce".to_owned(),
                        "restricted".to_owned(),
                    ),
                    (GATEWAY_CA_LABEL.to_owned(), "true".to_owned()),
                ])),
                ..ObjectMeta::default()
            },
            ..Namespace::default()
        };
        namespaces
            .patch(namespace, &apply, &Patch::Apply(&labeled))
            .await
            .map_err(|e| match e {
                kube::Error::Api(status) if status.code == 409 => format!(
                    "{namespace}'s Pod Security is set apart from l8s: {}; set pod-security.kubernetes.io/enforce=restricted yourself if its apps run under it",
                    status.message
                ),
                e => format!("labeling Namespace {namespace}: {e}"),
            })?;
        eprintln!(
            "{} Namespace {namespace}: restricted Pod Security, and the gateway's CA in each new pod.",
            if dry_run { "Would apply" } else { "Applied" }
        );
        if existed || !dry_run {
            self.fill(&issuer, settings, &ca, &target, held, policy)
                .await?;
        } else {
            create_key(
                issuer.operator,
                &settings.namespace,
                &self.user,
                self.label.clone(),
                self.expires,
                true,
            )
            .await?;
            eprintln!(
                "Would then apply ConfigMap {namespace}/{BUNDLE} and NetworkPolicy {namespace}/{NETWORK_POLICY}, and issue a key to {} into Secret {target}.",
                self.user
            );
        }
        eprintln!(
            "Give the apps' containers the variables below. Each new pod's containers also get SSL_CERT_FILE, REQUESTS_CA_BUNDLE, CURL_CA_BUNDLE, and NODE_EXTRA_CA_CERTS, naming /etc/l8s-ca-bundle/ca-certificates.crt, unless they set them, and with several hosts, each new pod runs on the K3s server; restart pods that started before, such as with kubectl -n {namespace} rollout restart deployment, so they do too, and if one ran on another host, whose root could read its key, then run l8s key rotate --secret {target} and restart them again."
        );
        Ok(format!(
            "env:\n  - name: OPENAI_BASE_URL\n    value: {url}\n  - name: L8S_MCP_URL\n    value: {}/mcp\n  - name: OPENAI_API_KEY\n    valueFrom:\n      secretKeyRef: {{name: {}, key: key}}\n",
            url.trim_end_matches("/v1"),
            target.name
        ))
    }

    /// Refuses what `target` holds unless it's no key, or a key this install can check: a live key
    /// of the User's at the label asked for, or one this install issued that has since closed or
    /// expired.
    fn check(&self, settings: &Settings, target: &KeySecret, held: &Held) -> Result<(), String> {
        if let Some(session) = &held.live {
            let mut kept = session.spec.label.clone();
            kept.sort();
            let mut asked = self.label.clone();
            asked.sort();
            if holder(session) != self.user || kept != asked {
                return Err(format!(
                    "Secret {target} holds {}'s live key at {}: l8s key close {} closes it, or pass --secret with another name",
                    holder(session),
                    tags(&kept),
                    session.name_any()
                ));
            }
        } else if let Some(found) = &held.secret
            && let Some(key) = found.data.as_ref().and_then(|d| d.get(SECRET_KEY))
        {
            match found.annotations().get(ISSUER) {
                Some(from) if *from == settings.namespace => {}
                Some(from) => {
                    let id = String::from(KeyHash::of(String::from_utf8_lossy(&key.0).trim()));
                    return Err(format!(
                        "Secret {target} holds a key from the install in {from}, which this one can't check: close it with l8s -n {from} key close {id}, then delete the Secret, or pass --secret with another name"
                    ));
                }
                None => {
                    return Err(format!(
                        "Secret {target} holds a key no install is recorded as issuing, which l8s can't check: delete the Secret, or pass --secret with another name"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Puts a live key in `target`, keeping the one `held` there, which `run` checked, or writing a
    /// new one that fails if the Secret changed since, so of two runs at once, one stops there.
    /// Without `--internet`, it closes the network policy first; with it, it opens the policy after.
    async fn fill(
        &self,
        issuer: &Issuer,
        settings: &Settings,
        ca: &[u8],
        target: &KeySecret,
        held: Held,
        policy: Option<String>,
    ) -> Result<(), String> {
        let namespace = &self.namespace;
        // Forced: l8s owns these, so a run puts back what an edit changed.
        let force = PatchParams {
            dry_run: issuer.dry_run,
            ..PatchParams::apply(FIELD_MANAGER).force()
        };
        let policies = Api::<NetworkPolicy>::namespaced(issuer.own.clone(), namespace);
        let excluded = if self.internet {
            excluded(&release_values(settings, true)?)?
        } else {
            Vec::new()
        };
        if !self.internet {
            self.close(settings, target, &policies, &force, policy)
                .await?;
        }
        let key = match held.live {
            Some(session) => {
                eprintln!(
                    "Secret {target} keeps its live key, expiring at {}; l8s key rotate --secret {target} replaces it.",
                    session.spec.expires_at.0
                );
                session.name_any()
            }
            None => String::from(KeyHash::of(
                &issuer
                    .write(
                        target,
                        held.secret,
                        &self.user,
                        self.label.clone(),
                        self.expires,
                    )
                    .await?
                    .key,
            )),
        };
        let (gateway_ca, bundle) = bundle(ca)?;
        let config_map = ConfigMap {
            metadata: ObjectMeta {
                name: Some(BUNDLE.to_owned()),
                ..ObjectMeta::default()
            },
            data: Some(BTreeMap::from([
                ("ca-certificates.crt".to_owned(), bundle),
                ("ca.crt".to_owned(), gateway_ca),
            ])),
            ..ConfigMap::default()
        };
        Api::<ConfigMap>::namespaced(issuer.own.clone(), namespace)
            .patch(BUNDLE, &force, &Patch::Apply(&config_map))
            .await
            .map_err(|e| format!("applying ConfigMap {namespace}/{BUNDLE}: {e}"))?;
        eprintln!(
            "{} ConfigMap {namespace}/{BUNDLE}: the gateway's CA, and the {} public ones of Mozilla's list this l8s carries.",
            if issuer.dry_run {
                "Would apply"
            } else {
                "Applied"
            },
            webpki_root_certs::TLS_SERVER_ROOT_CERTS.len()
        );
        if self.internet {
            self.open(
                issuer,
                settings,
                target,
                &policies,
                &force,
                (&key, &excluded),
            )
            .await?;
        }
        Ok(())
    }

    /// Closes the network policy to the internet before a key is written, unless it changed since
    /// `run` read it at `version`, or was made since, if it was missing. A run that writes the
    /// Secret after `run` read it, so that this run's write fails, opens the policy after that
    /// read, so this run can't close the policy over that run's.
    async fn close(
        &self,
        settings: &Settings,
        target: &KeySecret,
        policies: &Api<NetworkPolicy>,
        force: &PatchParams,
        version: Option<String>,
    ) -> Result<(), String> {
        let namespace = &self.namespace;
        let mut closed: NetworkPolicy =
            serde_json::from_value(network_policy(settings, None)).map_err(|e| e.to_string())?;
        let applied = if version.is_some() {
            closed.metadata.resource_version = version;
            policies
                .patch(NETWORK_POLICY, force, &Patch::Apply(&closed))
                .await
        } else {
            let create = PostParams {
                dry_run: force.dry_run,
                field_manager: force.field_manager.clone(),
            };
            policies.create(&create, &closed).await
        };
        applied.map_err(|e| match e {
            kube::Error::Api(status) if status.code == 409 => format!(
                "NetworkPolicy {namespace}/{NETWORK_POLICY} changed since l8s read it, as when another run applies it at the same time; run again to see what Secret {target} holds"
            ),
            e => format!("applying NetworkPolicy {namespace}/{NETWORK_POLICY}: {e}"),
        })?;
        eprintln!(
            "{} NetworkPolicy {namespace}/{NETWORK_POLICY}: pods there reach only cluster DNS, the gateway, and each other.",
            if force.dry_run {
                "Would apply"
            } else {
                "Applied"
            }
        );
        Ok(())
    }

    /// Opens the network policy to the internet for `key`, outside the `excluded` ranges, then checks that `target` still holds
    /// it, and closes the policy again if not, or if it can't tell: a tagged run that wrote the
    /// Secret since closed the policy before it wrote, and this run may have opened it after.
    async fn open(
        &self,
        issuer: &Issuer,
        settings: &Settings,
        target: &KeySecret,
        policies: &Api<NetworkPolicy>,
        force: &PatchParams,
        (key, excluded): (&str, &[String]),
    ) -> Result<(), String> {
        let namespace = &self.namespace;
        policies
            .patch(
                NETWORK_POLICY,
                force,
                &Patch::Apply(&network_policy(settings, Some((key, excluded)))),
            )
            .await
            .map_err(|e| format!("applying NetworkPolicy {namespace}/{NETWORK_POLICY}: {e}"))?;
        if !issuer.dry_run {
            let unsure = match issuer.held(target).await {
                Ok(now) if now.live.as_ref().is_some_and(|s| s.name_any() == key) => None,
                Ok(_) => Some(format!("Secret {target} changed while l8s connect ran")),
                Err(e) => Some(format!(
                    "{e}, so l8s can't tell whether Secret {target} still holds a public key"
                )),
            };
            if let Some(unsure) = unsure {
                return Err(
                    match policies
                        .patch(
                            NETWORK_POLICY,
                            force,
                            &Patch::Apply(&network_policy(settings, None)),
                        )
                        .await
                    {
                        Ok(_) => format!(
                            "{unsure}, so NetworkPolicy {namespace}/{NETWORK_POLICY} lets pods reach only cluster DNS, the gateway, and each other again; check the Secret, then run l8s connect again"
                        ),
                        Err(e) => format!(
                            "{unsure}, and closing NetworkPolicy {namespace}/{NETWORK_POLICY} to the internet again failed: {e}; empty its egress rules now, which stops all egress from the namespace's pods, with kubectl -n {namespace} patch networkpolicy {NETWORK_POLICY} --type json -p \"[{{op: add, path: /spec/egress, value: []}}]\""
                        ),
                    },
                );
            }
        }
        eprintln!(
            "{} NetworkPolicy {namespace}/{NETWORK_POLICY}: pods there reach only cluster DNS, the gateway, and each other, and HTTPS outside private addresses.",
            if issuer.dry_run {
                "Would apply"
            } else {
                "Applied"
            }
        );
        Ok(())
    }
}

/// The ranges `--internet` leaves out, as the release's download does: its values'
/// `egress.excludedCIDRs` and `egress.extraExcludedCIDRs`.
fn excluded(values: &Value) -> Result<Vec<String>, String> {
    let listed = |key: &str| -> Vec<String> {
        values
            .pointer(&format!("/egress/{key}"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|cidr| cidr.as_str().map(str::to_owned))
            .collect()
    };
    let excluded = listed("excludedCIDRs");
    if excluded.is_empty() {
        return Err("the release's chart has no egress.excludedCIDRs, the private ranges --internet leaves out: upgrade it with this l8s's l8s install first".to_owned());
    }
    Ok([excluded, listed("extraExcludedCIDRs")].concat())
}

/// Egress from every pod in the namespace to cluster DNS, the gateway, the namespace's own pods,
/// and with `internet`, a key's ID and the ranges left out, HTTPS outside those. The policy names
/// that key, so opening it for a new key always changes it.
fn network_policy(settings: &Settings, internet: Option<(&str, &[String])>) -> Value {
    let mut egress = vec![
        json!({
            "to": [{
                "namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "kube-system"}},
                "podSelector": {"matchLabels": {"k8s-app": "kube-dns"}},
            }],
            "ports": [{"port": 53, "protocol": "UDP"}, {"port": 53, "protocol": "TCP"}],
        }),
        json!({
            "to": [{
                "namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": settings.namespace}},
                "podSelector": {"matchLabels": {
                    "app.kubernetes.io/name": "l8s",
                    "app.kubernetes.io/instance": settings.release,
                    "app.kubernetes.io/component": "gateway",
                }},
            }],
            "ports": [{"port": "https", "protocol": "TCP"}],
        }),
        json!({"to": [{"podSelector": {}}]}),
    ];
    let mut annotations = BTreeMap::new();
    if let Some((key, excluded)) = internet {
        let (v6, v4): (Vec<&String>, Vec<&String>) =
            excluded.iter().partition(|cidr| cidr.contains(':'));
        egress.push(json!({
            "to": [
                {"ipBlock": {"cidr": "0.0.0.0/0", "except": v4}},
                {"ipBlock": {"cidr": "::/0", "except": v6}},
            ],
            "ports": [{"port": 443, "protocol": "TCP"}],
        }));
        annotations.insert(INTERNET_FOR, key);
    }
    json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": {"name": NETWORK_POLICY, "annotations": annotations},
        "spec": {"podSelector": {}, "policyTypes": ["Egress"], "egress": egress},
    })
}

/// The gateway's URL in the cluster, at the Service name its certificate names, and its `ca.crt`,
/// once the chart's `MutatingAdmissionPolicy` is there to give pods that CA.
async fn gateway(own: Client, settings: &Settings) -> Result<(String, Vec<u8>), String> {
    let (ca, leaf) = gateway_certificates(own.clone(), settings).await?;
    let host = settings.gateway_host();
    certified_address(&leaf, std::slice::from_ref(&host)).map_err(|_| {
        format!(
            "the gateway's certificate doesn't name {host}, its name in the cluster; a certificate of your own must"
        )
    })?;
    let service = Api::<Service>::namespaced(own.clone(), &settings.namespace)
        .get(&settings.release)
        .await
        .map_err(|e| format!("reading Service {}: {e}", settings.release))?;
    let cluster_name: String = format!("l8s-{}-{}", settings.namespace, settings.release)
        .chars()
        .take(63)
        .collect();
    let policy = format!("{}-gateway-ca", cluster_name.trim_end_matches('-'));
    let found = Api::<MutatingAdmissionPolicy>::all(own)
        .get_opt(&policy)
        .await
        .map_err(|e| format!("reading MutatingAdmissionPolicy {policy}: {e}"))?;
    if found.is_none() {
        return Err(format!(
            "no MutatingAdmissionPolicy {policy}, which gives pods the gateway's CA: install the chart with clusterResources=true, or ask a cluster admin to apply its templates/cluster.yaml"
        ));
    }
    Ok((gateway_url(&host, service_port(&service)), ca))
}

/// The gateway's CA alone, and followed by Mozilla's public CAs, each in PEM.
fn bundle(ca: &[u8]) -> Result<(String, String), String> {
    let lf = EncodeConfig::new().set_line_ending(LineEnding::LF);
    let gateway = CertificateDer::pem_slice_iter(ca)
        .map(|c| c.map(|c| pem::encode_config(&Pem::new("CERTIFICATE", c.to_vec()), lf)))
        .collect::<Result<String, _>>()
        .map_err(|e| format!("the gateway's ca.crt: {e:?}"))?;
    if gateway.is_empty() {
        return Err("the gateway's Secret holds no certificate in ca.crt".to_owned());
    }
    let public: String = webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .map(|c| pem::encode_config(&Pem::new("CERTIFICATE", c.to_vec()), lf))
        .collect();
    Ok((gateway.clone(), gateway + &public))
}

#[cfg(test)]
mod tests {
    use super::*;

    use kube::api::DeleteParams;

    use crate::config::{Dirs, File, Flags};

    #[test]
    fn the_bundle_holds_the_gateway_s_ca_then_every_public_one() {
        let ca = include_bytes!("../../tests/fixtures/gateway.pem");
        let (gateway, trusted) = bundle(ca).unwrap();
        let parsed: Vec<CertificateDer<'_>> = CertificateDer::pem_slice_iter(trusted.as_bytes())
            .collect::<Result<_, _>>()
            .unwrap();
        let first = CertificateDer::pem_slice_iter(ca).next().unwrap().unwrap();
        assert_eq!(parsed.first(), Some(&first));
        assert_eq!(
            parsed.len(),
            1 + webpki_root_certs::TLS_SERVER_ROOT_CERTS.len()
        );
        assert!(trusted.starts_with(&gateway) && !trusted.contains('\r'));
        assert!(bundle("not a certificate".as_bytes()).is_err());
    }

    #[test]
    fn pods_reach_dns_the_gateway_and_each_other_and_the_internet_only_when_asked() {
        let settings = Settings::resolve(
            Flags::default(),
            File::default(),
            Dirs {
                config: "config".into(),
                cache: "cache".into(),
            },
        );
        let closed = network_policy(&settings, None);
        assert_eq!(closed["spec"]["policyTypes"], json!(["Egress"]));
        assert_eq!(closed["metadata"]["annotations"], json!({}));
        let egress = closed["spec"]["egress"].as_array().unwrap();
        assert_eq!(egress.len(), 3);
        assert_eq!(
            egress[1]["to"][0]["podSelector"]["matchLabels"]["app.kubernetes.io/instance"],
            "lemonade"
        );
        assert_eq!(
            egress[1]["ports"],
            json!([{"port": "https", "protocol": "TCP"}])
        );
        let values: Value = serde_saphyr::from_str(include_str!(
            "../../../../deploy/chart/lemonnetes/values.yaml"
        ))
        .unwrap();
        let mut given = values.clone();
        given["egress"]["extraExcludedCIDRs"] = json!(["203.0.113.0/24", "2001:db8::/32"]);
        let excluded = excluded(&given).unwrap();
        let open = network_policy(&settings, Some(("0123", &excluded)));
        assert_eq!(open["metadata"]["annotations"][INTERNET_FOR], "0123");
        let https = &open["spec"]["egress"][3];
        assert_eq!(https["ports"], json!([{"port": 443, "protocol": "TCP"}]));
        let v4 = https["to"][0]["ipBlock"]["except"].as_array().unwrap();
        assert_eq!(
            (&v4[1], v4.last().unwrap()),
            (&json!("10.0.0.0/8"), &json!("203.0.113.0/24"))
        );
        assert_eq!(https["to"][1]["ipBlock"]["cidr"], "::/0");
        assert_eq!(
            https["to"][1]["ipBlock"]["except"]
                .as_array()
                .unwrap()
                .last()
                .unwrap(),
            "2001:db8::/32"
        );
        let mut older = values;
        older["egress"]
            .as_object_mut()
            .unwrap()
            .remove("excludedCIDRs");
        assert!(
            super::excluded(&older)
                .unwrap_err()
                .contains("egress.excludedCIDRs")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_internet_is_refused_to_a_tagged_key_before_anything_is_applied() {
        let settings = Settings::resolve(
            Flags::default(),
            File::default(),
            Dirs {
                config: "config".into(),
                cache: "cache".into(),
            },
        );
        let request = Request {
            namespace: "demo-app".to_owned(),
            user: "alice".to_owned(),
            label: vec!["finance".to_owned(), "legal".to_owned()],
            expires: SignedDuration::from_hours(24),
            secret: "l8s-key".to_owned(),
            internet: true,
        };
        let refused = request.run(&settings, false).await.unwrap_err();
        assert!(
            refused.starts_with("--internet would let data at finance,legal leave"),
            "{refused}"
        );
    }

    #[test]
    fn a_key_is_kept_or_replaced_only_when_this_install_can_check_it() {
        let settings = Settings::resolve(
            Flags::default(),
            File::default(),
            Dirs {
                config: "config".into(),
                cache: "cache".into(),
            },
        );
        let request = Request {
            namespace: "demo-app".to_owned(),
            user: "alice".to_owned(),
            label: vec![],
            expires: SignedDuration::from_hours(24),
            secret: "l8s-key".to_owned(),
            internet: true,
        };
        let target = KeySecret {
            namespace: "demo-app".to_owned(),
            name: "l8s-key".to_owned(),
        };
        let stored = |issuer: Option<&str>| -> Option<k8s_openapi::api::core::v1::Secret> {
            let annotations = issuer.map(|i| json!({ISSUER: i})).unwrap_or(json!({}));
            Some(
                serde_json::from_value(json!({
                    "metadata": {"name": "l8s-key", "annotations": annotations},
                    "data": {SECRET_KEY: "bDhzLWtleQ=="},
                }))
                .unwrap(),
            )
        };
        let session = |user: &str, label: &[&str]| -> Option<control::crd::Session> {
            Some(
                serde_json::from_value(json!({
                    "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
                    "kind": "Session",
                    "metadata": {"name": "0".repeat(64), "ownerReferences": [{
                        "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
                        "kind": "User", "name": user, "uid": "u",
                    }]},
                    "spec": {"label": label, "expiresAt": "2100-01-01T00:00:00Z"},
                }))
                .unwrap(),
            )
        };
        let held = |secret, live| Held { secret, live };
        let check = |h: &Held| request.check(&settings, &target, h);
        assert_eq!(check(&held(None, None)), Ok(()));
        assert_eq!(check(&held(stored(Some("lemonade")), None)), Ok(()));
        assert_eq!(
            check(&held(stored(Some("lemonade")), session("alice", &[]))),
            Ok(())
        );
        let foreign = check(&held(stored(Some("other")), None)).unwrap_err();
        assert!(
            foreign.starts_with("Secret demo-app/l8s-key holds a key from the install in other,"),
            "{foreign}"
        );
        assert!(
            foreign.contains(&format!(
                "l8s -n other key close {}",
                String::from(KeyHash::of("l8s-key"))
            )),
            "{foreign}"
        );
        let unknown = check(&held(stored(None), None)).unwrap_err();
        assert!(
            unknown.starts_with("Secret demo-app/l8s-key holds a key no install is recorded"),
            "{unknown}"
        );
        let tagged = check(&held(
            stored(Some("lemonade")),
            session("alice", &["finance"]),
        ))
        .unwrap_err();
        assert!(
            tagged.starts_with("Secret demo-app/l8s-key holds alice's live key at finance:"),
            "{tagged}"
        );
        assert!(check(&held(stored(Some("lemonade")), session("bob", &[]))).is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn a_close_from_a_stale_read_leaves_the_policy_an_internet_run_opened_since() {
        let kubeconfig = std::env::var("L8S_KUBECONFIG")
            .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
        let settings = Settings::resolve(
            Flags {
                kubeconfig: Some(kubeconfig.into()),
                ..Flags::default()
            },
            File::default(),
            Dirs {
                config: "config".into(),
                cache: "cache".into(),
            },
        );
        let client = settings.client(false).await.unwrap();
        let namespace = format!("l8s-cli-close-{}", std::process::id());
        let force = PatchParams::apply(FIELD_MANAGER).force();
        let namespaces = Api::<Namespace>::all(client.clone());
        namespaces
            .patch(
                &namespace,
                &force,
                &Patch::Apply(json!({
                    "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": namespace}
                })),
            )
            .await
            .unwrap();
        let request = Request {
            namespace: namespace.clone(),
            user: "alice".to_owned(),
            label: vec!["finance".to_owned()],
            expires: SignedDuration::from_hours(24),
            secret: "l8s-key".to_owned(),
            internet: false,
        };
        let target = KeySecret {
            namespace: namespace.clone(),
            name: "l8s-key".to_owned(),
        };
        let policies = Api::<NetworkPolicy>::namespaced(client.clone(), &namespace);
        // Read missing, then made by an --internet run, as `open` applies it.
        policies
            .patch(
                NETWORK_POLICY,
                &force,
                &Patch::Apply(&network_policy(&settings, Some(("first", &[])))),
            )
            .await
            .unwrap();
        let over_made = request
            .close(&settings, &target, &policies, &force, None)
            .await;
        // Read open for a key that has since expired, then opened for a new one.
        let stale = policies
            .get(NETWORK_POLICY)
            .await
            .unwrap()
            .resource_version();
        policies
            .patch(
                NETWORK_POLICY,
                &force,
                &Patch::Apply(&network_policy(&settings, Some(("second", &[])))),
            )
            .await
            .unwrap();
        let over_opened = request
            .close(&settings, &target, &policies, &force, stale)
            .await;
        let kept = policies.get(NETWORK_POLICY).await.unwrap();
        let current = request
            .close(
                &settings,
                &target,
                &policies,
                &force,
                kept.resource_version(),
            )
            .await;
        let closed = policies.get(NETWORK_POLICY).await.unwrap();
        namespaces
            .delete(&namespace, &DeleteParams::default())
            .await
            .unwrap();

        let applied = |key| serde_json::from_value::<NetworkPolicy>(network_policy(&settings, key));
        for refused in [&over_made, &over_opened] {
            let refused = refused.as_ref().unwrap_err();
            assert!(
                refused.starts_with(&format!(
                    "NetworkPolicy {namespace}/{NETWORK_POLICY} changed since l8s read it"
                )),
                "{refused}"
            );
        }
        assert_eq!(
            kept.annotations().get(INTERNET_FOR).map(String::as_str),
            Some("second")
        );
        assert_eq!(kept.spec, applied(Some(("second", &[]))).unwrap().spec);
        assert_eq!(current, Ok(()));
        assert!(closed.annotations().get(INTERNET_FOR).is_none());
        assert_eq!(closed.spec, applied(None).unwrap().spec);
    }
}
