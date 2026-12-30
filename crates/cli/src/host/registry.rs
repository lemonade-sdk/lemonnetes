//! The registry several hosts pull from: its CA, which `l8s install` makes on the K3s server and
//! keeps off the cluster, its certificate, and K3s's registries.yaml that trusts it.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Stdio};

use k8s_openapi::jiff::{Timestamp, ToSpan, Zoned, tz::TimeZone};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, date_time_ymd,
};

use crate::cmd::join::registry_of;
use crate::plan::{Input, Run, Step};

/// Where every host keeps the registry's configuration and CA, as several-hosts.md step 2 writes
/// them on the K3s server.
pub const REGISTRIES: &str = "/etc/rancher/k3s/registries.yaml";
pub const REGISTRY_CA: &str = "/etc/rancher/k3s/l8s-registry-ca.crt";
/// The port zot listens on, as the chart's `zot.service.nodePort`.
pub const REGISTRY_PORT: u16 = 30050;
/// The CA's files in l8s's own config directory, on the K3s server but off the cluster.
pub const CA_CERT: &str = "registry-ca.crt";
pub const CA_KEY: &str = "registry-ca.key";
const CA_NAME: &str = "Lemonnetes registry CA";
/// A CA for ten years; a certificate for 825 days, the most Apple's platforms accept.
const CA_DAYS: i64 = 3650;
const CERT_DAYS: i64 = 825;

/// K3s's registries.yaml for `registry`: pull from the other hosts first, then from `registry`,
/// trusting `REGISTRY_CA`.
pub fn registries_yaml(registry: &str) -> String {
    format!(
        "mirrors:\n  \"*\":\n  \"{registry}\":\nconfigs:\n  \"{registry}\":\n    tls:\n      ca_file: {REGISTRY_CA}\n"
    )
}

/// The file at `path`, if it's there, read through sudo where only root may read it, as a
/// registries.yaml someone else wrote, which may hold a registry's password.
pub fn read_root(path: &str) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            let output = Command::new("sudo")
                .args(["cat", "--", path])
                .stdin(Stdio::inherit())
                .stderr(Stdio::inherit())
                .output()
                .map_err(|e| format!("sudo cat {path}: {e}"))?;
            if !output.status.success() {
                return Err(format!(
                    "{path}: only root may read it, and sudo cat {path} failed"
                ));
            }
            String::from_utf8(output.stdout)
                .map(Some)
                .map_err(|e| format!("{path}: {e}"))
        }
        Err(e) => Err(format!("{path}: {e}")),
    }
}

/// The step that writes registries.yaml for `registry`, where `existing`, the file already here,
/// is missing or l8s's own; none where its owner already added l8s's entries; otherwise a refusal,
/// since l8s never edits someone else's.
pub fn registries_steps(existing: Option<&str>, registry: &str) -> Result<Vec<Step>, String> {
    let ours = registries_yaml(registry);
    match existing.filter(|text| !text.trim().is_empty()) {
        Some(text) if !is_ours(text) => {
            if registry_of(text).is_ok_and(|named| named == registry) {
                return Ok(Vec::new());
            }
            Err(format!(
                "{REGISTRIES} is here, and l8s didn't write it: add l8s's entries to it yourself, keeping yours, and run l8s again, or remove it. Its entries:\n{ours}"
            ))
        }
        _ => {
            let mut run = Run::root(["install", "-D", "-m", "0644", "/dev/stdin", REGISTRIES]);
            run.stdin = Some(Input::Bytes {
                bytes: ours.into_bytes(),
                shown: format!(
                    "registries.yaml: pull from the other hosts, then from {registry} with that CA"
                ),
            });
            Ok(vec![Step::Run(run)])
        }
    }
}

/// Whether `text`, a registries.yaml, is the one l8s writes, for whichever registry.
pub fn is_ours(text: &str) -> bool {
    registry_of(text).is_ok_and(|registry| text == registries_yaml(&registry))
}

/// Makes `params` valid from yesterday, for clocks a little behind, until `days` from now.
fn valid_for(params: &mut CertificateParams, days: i64) -> Result<(), String> {
    let today = Zoned::new(Timestamp::now(), TimeZone::UTC);
    let [from, until] = [-1, days].map(|days| {
        let date = today
            .checked_add(days.days())
            .map_err(|e| e.to_string())?
            .date();
        let month = u8::try_from(date.month()).map_err(|e| e.to_string())?;
        let day = u8::try_from(date.day()).map_err(|e| e.to_string())?;
        Ok::<_, String>(date_time_ymd(i32::from(date.year()), month, day))
    });
    params.not_before = from?;
    params.not_after = until?;
    Ok(())
}

/// The CA's parameters; the same each time, so a certificate signed later names it as its issuer.
fn ca_params() -> CertificateParams {
    let mut params = CertificateParams::default();
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, CA_NAME);
    params.distinguished_name = name;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params
}

/// Makes the registry's CA in `dir`, unless it's there: its key readable by you alone.
pub fn make_ca(dir: &Path) -> Result<(), String> {
    let (cert, key) = (dir.join(CA_CERT), dir.join(CA_KEY));
    if cert.exists() && key.exists() {
        return Ok(());
    }
    let pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|e| e.to_string())?;
    let mut params = ca_params();
    valid_for(&mut params, CA_DAYS)?;
    let ca = params.self_signed(&pair).map_err(|e| e.to_string())?;
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    write_private(&key, pair.serialize_pem().as_bytes())?;
    fs::write(&cert, ca.pem()).map_err(|e| format!("{}: {e}", cert.display()))
}

/// Writes `bytes` to `path`, readable by you alone.
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(
        &mut options
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?,
        bytes,
    )
    .map_err(|e| format!("{}: {e}", path.display()))
}

/// The registry's serving certificate and key, in PEM, for `host`, the registry's host as hosts
/// reach it, and for the registry's Service in `namespace`, signed by the CA in `dir`.
pub fn certificate(dir: &Path, host: &str, namespace: &str) -> Result<(String, String), String> {
    let key = match fs::read_to_string(dir.join(CA_KEY)) {
        Ok(key) => key,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(format!(
                "{} holds no registry CA key: l8s install makes it on the K3s server, where the registry's certificate is signed",
                dir.display()
            ));
        }
        Err(e) => return Err(format!("{}: {e}", dir.join(CA_KEY).display())),
    };
    let ca_key = KeyPair::from_pem(&key).map_err(|e| format!("{CA_KEY}: {e}"))?;
    let issuer = Issuer::new(ca_params(), ca_key);
    let mut params = CertificateParams::new(vec![
        host.to_owned(),
        format!("l8s-registry.{namespace}.svc"),
    ])
    .map_err(|e| e.to_string())?;
    params.distinguished_name.push(DnType::CommonName, host);
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    valid_for(&mut params, CERT_DAYS)?;
    let pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|e| e.to_string())?;
    let cert = params
        .signed_by(&pair, &issuer)
        .map_err(|e| e.to_string())?;
    Ok((cert.pem(), pair.serialize_pem()))
}

#[cfg(test)]
mod tests {
    use super::*;

    use rustls_pki_types::pem::PemObject;
    use rustls_pki_types::{CertificateDer, ServerName, UnixTime};

    const OTHERS: &str = "mirrors:\n  docker.io:\n    endpoint:\n      - \"https://mirror.example.lan:5000\"\nconfigs:\n  \"mirror.example.lan:5000\":\n    auth:\n      username: alice\n      password: \"0123\"\n";

    #[test]
    fn l8s_writes_its_own_registries_yaml_and_never_edits_another() {
        let registry = "server.example.lan:30050";
        let written = |existing: Option<&str>| {
            registries_steps(existing, registry)
                .map(|steps| steps.iter().map(ToString::to_string).collect::<Vec<_>>())
        };
        let fresh = written(None).unwrap();
        assert_eq!(fresh.len(), 1);
        assert!(
            fresh[0].contains("install -D -m 0644 /dev/stdin /etc/rancher/k3s/registries.yaml"),
            "{fresh:?}"
        );
        assert_eq!(written(Some("")).unwrap(), fresh);
        // Its own, for this registry or one an earlier install named.
        for earlier in [registry, "192.0.2.10:30500"] {
            let text = registries_yaml(earlier);
            assert_eq!(written(Some(&text)).unwrap(), fresh);
        }
        let refused = written(Some(OTHERS)).unwrap_err();
        assert!(refused.contains("l8s didn't write it"), "{refused}");
        assert!(refused.ends_with(&registries_yaml(registry)), "{refused}");
        // Someone else's with l8s's entries added by hand stays as it is.
        let merged = format!("{OTHERS}  \"{registry}\":\n    tls:\n      ca_file: {REGISTRY_CA}\n");
        assert!(!is_ours(&merged));
        assert_eq!(written(Some(&merged)).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn the_registry_s_ca_is_made_once_with_its_key_yours_alone_and_signs_its_certificate() {
        let dir = std::env::temp_dir().join(format!("l8s-registry-ca-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        make_ca(&dir).unwrap();
        let ca = fs::read(dir.join(CA_CERT)).unwrap();
        webpki::anchor_from_trusted_cert(&CertificateDer::from_pem_slice(&ca).unwrap()).unwrap();
        make_ca(&dir).unwrap();
        assert_eq!(
            fs::read(dir.join(CA_CERT)).unwrap(),
            ca,
            "a second run keeps the CA"
        );
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(
                &fs::metadata(dir.join(CA_KEY)).unwrap().permissions()
            ) & 0o777,
            0o600
        );
        let (cert, _) = certificate(&dir, "192.0.2.10", "lemonade").unwrap();
        let anchor = CertificateDer::from_pem_slice(&ca).unwrap();
        let anchors = [webpki::anchor_from_trusted_cert(&anchor)
            .unwrap()
            .to_owned()];
        let leaf = CertificateDer::from_pem_slice(cert.as_bytes()).unwrap();
        let end = webpki::EndEntityCert::try_from(&leaf).unwrap();
        end.verify_for_usage(
            webpki::ALL_VERIFICATION_ALGS,
            &anchors,
            &[],
            UnixTime::now(),
            webpki::KeyUsage::server_auth(),
            None,
            None,
        )
        .unwrap();
        for name in ["192.0.2.10", "l8s-registry.lemonade.svc"] {
            end.verify_is_valid_for_subject_name(&ServerName::try_from(name).unwrap())
                .unwrap();
        }
        assert!(
            end.verify_is_valid_for_subject_name(&ServerName::try_from("other.example").unwrap())
                .is_err()
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
