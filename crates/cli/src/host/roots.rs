//! Root certificates the chart's download and `ROCm` build Jobs trust besides the public CAs in Lemonade's image,
//! for a network that re-signs HTTPS with its own CA, as a corporate TLS inspection does: on a Mac, the CAs added
//! to its keychains, which Rancher Desktop's virtual machine trusts but no container does, or those of a file.

use std::path::{Path, PathBuf};
use std::process::Command;

use pem::{EncodeConfig, LineEnding, Pem};
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;
use serde_json::json;
use x509_cert::der::Decode;

use crate::plan::Step;

/// The keychain holding the certificates a Mac's admin or its device management added. Apple's own roots, in
/// `SystemRootCertificates.keychain`, stay out: Lemonade's image has the same public CAs.
pub const SYSTEM_KEYCHAIN: &str = "/Library/Keychains/System.keychain";
/// The user's own keychain, under their home, where a CA they added for themselves goes.
pub const LOGIN_KEYCHAIN: &str = "Library/Keychains/login.keychain-db";
/// What `--trust-ca` takes to trust no more CAs than the image's.
pub const NONE: &str = "none";

/// The chart's `trustedCAs`: certificates in PEM, and where they come from, as the plan says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedCas {
    /// Each certificate in PEM, once; empty to trust none beyond the image's.
    pub pem: String,
    pub count: usize,
    /// Where they come from, as the plan says.
    pub source: String,
}

impl TrustedCas {
    /// What `--trust-ca` names: `none`, which clears the release's `trustedCAs`, or a file of certificates in PEM,
    /// each of which the Jobs trust.
    pub fn of_flag(path: &Path) -> Result<Self, String> {
        if path == Path::new(NONE) {
            return Ok(Self {
                pem: String::new(),
                count: 0,
                source: "--trust-ca none".to_owned(),
            });
        }
        let named = format!("--trust-ca {}", path.display());
        let text = std::fs::read(path).map_err(|e| format!("{named}: {e}"))?;
        if String::from_utf8_lossy(&text).contains("PRIVATE KEY") {
            return Err(format!(
                "{named} holds a private key, which belongs off the cluster: keep only the CA's certificate in it"
            ));
        }
        Self::of(&text, false, named.clone())?.ok_or_else(|| format!("{named} holds no certificate in PEM"))
    }

    /// The CAs added to this Mac's System keychain and, under `home`, its login keychain, as `security` exports
    /// them; none if they hold no CA, or `security` can't read them.
    pub fn of_keychains(home: Option<&Path>) -> Option<Self> {
        let keychains =
            std::iter::once(PathBuf::from(SYSTEM_KEYCHAIN)).chain(home.map(|home| home.join(LOGIN_KEYCHAIN)));
        let mut exported = Vec::new();
        for keychain in keychains.filter(|keychain| keychain.exists()) {
            if let Ok(output) = Command::new("/usr/bin/security")
                .args(["find-certificate", "-a", "-p"])
                .arg(&keychain)
                .output()
                && output.status.success()
            {
                exported.extend(output.stdout);
                exported.push(b'\n');
            }
        }
        Self::keychain_cas(&exported)
    }

    /// The CAs in `exported`, PEM as `security find-certificate -p` writes it: only certificates whose basic
    /// constraints make them a CA, since a keychain also holds the Mac's own certificates, such as
    /// `com.apple.systemdefault`, which sign nothing.
    pub fn keychain_cas(exported: &[u8]) -> Option<Self> {
        let source = "the CAs added to this Mac's System and login keychains";
        Self::of(exported, true, source.to_owned()).ok().flatten()
    }

    /// The certificates in `text`, each once, from `source`; with `cas_only`, only CAs, skipping any that
    /// doesn't parse. None if none is left.
    fn of(text: &[u8], cas_only: bool, source: String) -> Result<Option<Self>, String> {
        let mut kept: Vec<Vec<u8>> = Vec::new();
        for der in CertificateDer::pem_slice_iter(text) {
            let der = match der {
                Ok(der) => der,
                Err(_) if cas_only => continue,
                Err(e) => return Err(format!("{source}: {e:?}")),
            };
            if let Err(e) = x509_cert::Certificate::from_der(&der) {
                if cas_only {
                    continue;
                }
                return Err(format!("{source}: {e}"));
            }
            let bytes: &[u8] = &der;
            if cas_only && !is_ca(bytes) {
                continue;
            }
            if !kept.iter().any(|seen| seen.as_slice() == bytes) {
                kept.push(bytes.to_vec());
            }
        }
        if kept.is_empty() {
            return Ok(None);
        }
        let lf = EncodeConfig::new().set_line_ending(LineEnding::LF);
        Ok(Some(Self {
            count: kept.len(),
            pem: kept
                .into_iter()
                .map(|der| pem::encode_config(&Pem::new("CERTIFICATE", der), lf))
                .collect(),
            source,
        }))
    }

    /// The chart's `trustedCAs`, in `path`, a file only you may read; the plan names how many, not the PEM.
    pub fn chart_values(&self, path: PathBuf) -> Step {
        let shown = if self.count == 0 {
            format!("{{\"trustedCAs\":\"\"}}, as {} asks, so the Jobs trust only the image's CAs", self.source)
        } else {
            format!(
                "{{\"trustedCAs\":\"{} CA certificate{} in PEM\"}}, from {}, which the download and ROCm build Jobs trust besides the image's, for HTTPS that a TLS-inspecting network re-signs",
                self.count,
                if self.count == 1 { "" } else { "s" },
                self.source
            )
        };
        Step::Private {
            path,
            text: json!({"trustedCAs": self.pem}).to_string(),
            shown,
        }
    }
}

/// Whether the certificate `der` has basic constraints with `cA` true, as DER encodes the extension: its OID,
/// 2.5.29.19, an optional critical flag, then an OCTET STRING holding a SEQUENCE that starts with TRUE.
fn is_ca(der: &[u8]) -> bool {
    const OID: [u8; 5] = [0x06, 0x03, 0x55, 0x1d, 0x13];
    let Some(at) = der.windows(OID.len()).position(|window| window == OID) else {
        return false;
    };
    let mut rest = &der[at + OID.len()..];
    if rest.starts_with(&[0x01, 0x01]) {
        rest = rest.get(3..).unwrap_or_default();
    }
    // OCTET STRING and SEQUENCE, each with a short length, as basic constraints always fit in one.
    matches!(rest, [0x04, _, 0x30, length, 0x01, 0x01, 0xff, ..] if *length >= 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GATEWAY: &str = include_str!("../../tests/fixtures/gateway.pem");

    #[test]
    fn a_file_s_certificates_are_each_trusted_once_and_a_key_or_nothing_is_refused() {
        let dir = std::env::temp_dir().join(format!("l8s-roots-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let twice = dir.join("twice.pem");
        std::fs::write(&twice, format!("{GATEWAY}\n{GATEWAY}")).unwrap();
        let trusted = TrustedCas::of_flag(&twice).unwrap();
        assert_eq!(trusted.count, 1);
        assert!(trusted.pem.starts_with("-----BEGIN CERTIFICATE-----\n"), "{}", trusted.pem);
        let key = dir.join("key.pem");
        std::fs::write(&key, format!("{GATEWAY}-----BEGIN PRIVATE KEY-----\n")).unwrap();
        assert!(TrustedCas::of_flag(&key).unwrap_err().contains("private key"));
        let empty = dir.join("empty.pem");
        std::fs::write(&empty, "").unwrap();
        assert!(TrustedCas::of_flag(&empty).unwrap_err().contains("no certificate"));
        assert!(TrustedCas::of_flag(&dir.join("missing.pem")).is_err());
        let none = TrustedCas::of_flag(Path::new(NONE)).unwrap();
        assert_eq!((none.count, none.pem.as_str()), (0, ""));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_keychain_gives_only_its_cas() {
        let key = || rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
        let ca = params.self_signed(&key()).unwrap().pem();
        let leaf = rcgen::CertificateParams::new(vec!["com.apple.systemdefault".to_owned()])
            .unwrap()
            .self_signed(&key())
            .unwrap()
            .pem();
        let found = TrustedCas::keychain_cas(format!("{leaf}{ca}{ca}").as_bytes()).unwrap();
        assert_eq!(found.count, 1);
        assert_eq!(found.pem.trim(), ca.replace("\r\n", "\n").trim());
        assert_eq!(TrustedCas::keychain_cas(leaf.as_bytes()), None);
        assert_eq!(TrustedCas::keychain_cas(b""), None);
    }

    #[test]
    fn the_plan_names_how_many_cas_and_never_their_pem() {
        let trusted = TrustedCas {
            pem: GATEWAY.to_owned(),
            count: 2,
            source: "the CAs added to this Mac's System and login keychains".to_owned(),
        };
        let Step::Private { text, shown, .. } = trusted.chart_values(PathBuf::from("v.json")) else {
            unreachable!()
        };
        assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap()["trustedCAs"], GATEWAY);
        assert!(!shown.contains("BEGIN"), "{shown}");
        assert!(shown.contains("2 CA certificates in PEM"), "{shown}");
    }
}
