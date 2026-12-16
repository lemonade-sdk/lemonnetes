//! The registry several hosts pull from: its CA, which `l8s install` makes on the K3s server and
//! keeps off the cluster, its certificate, and K3s's registries.yaml that trusts it.

use std::fs;
use std::path::Path;

use k8s_openapi::jiff::{Timestamp, ToSpan, Zoned, tz::TimeZone};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair, KeyUsagePurpose,
    PKCS_ECDSA_P256_SHA256, date_time_ymd,
};

/// Where every host keeps the registry's configuration and CA, as several-hosts.md step 2 writes
/// them on the K3s server.
pub const REGISTRIES: &str = "/etc/rancher/k3s/registries.yaml";
pub const REGISTRY_CA: &str = "/etc/rancher/k3s/l8s-registry-ca.crt";
/// The port zot listens on, as the chart's `zot.service.nodePort`.
pub const REGISTRY_PORT: u16 = 30500;
/// The CA's files in l8s's own config directory, on the K3s server but off the cluster.
pub const CA_CERT: &str = "registry-ca.crt";
pub const CA_KEY: &str = "registry-ca.key";
const CA_NAME: &str = "Lemonnetes registry CA";
/// A CA for ten years.
const CA_DAYS: i64 = 3650;

/// K3s's registries.yaml for `registry`: pull from the other hosts first, then from `registry`,
/// trusting `REGISTRY_CA`.
pub fn registries_yaml(registry: &str) -> String {
    format!(
        "mirrors:\n  \"*\":\n  \"{registry}\":\nconfigs:\n  \"{registry}\":\n    tls:\n      ca_file: {REGISTRY_CA}\n"
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    use rustls_pki_types::CertificateDer;
    use rustls_pki_types::pem::PemObject;

    #[test]
    fn the_registry_s_ca_is_made_once_with_its_key_yours_alone() {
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
        fs::remove_dir_all(&dir).unwrap();
    }
}
