//! The registry several hosts pull from: its CA, which `l8s install` makes on the K3s server and
//! keeps off the cluster, its certificate, and K3s's registries.yaml that trusts it.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Stdio};

use k8s_openapi::jiff::{Timestamp, ToSpan, Zoned, tz::TimeZone};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, date_time_ymd,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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

/// Which entries of registries.yaml l8s wrote, beside it, so `l8s uninstall` removes those alone.
pub const REGISTRIES_OWNED: &str = "/etc/rancher/k3s/registries.l8s.json";
/// registries.yaml as it was before l8s first added its entries to it.
pub const REGISTRIES_BACKUP: &str = "/etc/rancher/k3s/registries.yaml.before-l8s";
const SECTIONS: [&str; 2] = ["mirrors", "configs"];

/// The entries of registries.yaml l8s wrote, by registry, in each of its sections.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owned {
    pub mirrors: BTreeSet<String>,
    pub configs: BTreeSet<String>,
}

impl Owned {
    fn section(&self, section: &str) -> &BTreeSet<String> {
        if section == "mirrors" {
            &self.mirrors
        } else {
            &self.configs
        }
    }

    fn section_mut(&mut self, section: &str) -> &mut BTreeSet<String> {
        if section == "mirrors" {
            &mut self.mirrors
        } else {
            &mut self.configs
        }
    }
}

/// registries.yaml on this host, as l8s finds it before writing its own entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Existing {
    /// The file's text, if it's there.
    pub text: Option<String>,
    /// The entries l8s wrote, as `REGISTRIES_OWNED` records them.
    pub owned: Owned,
    /// `REGISTRIES_BACKUP` is there already.
    pub backed_up: bool,
}

/// The file at `path`, if it's there, read through sudo where only root may read it, as a
/// registries.yaml l8s merged into, which may hold a registry's password.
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

impl Existing {
    pub fn this() -> Result<Self, String> {
        let owned = match read_root(REGISTRIES_OWNED)? {
            Some(text) => {
                serde_json::from_str(&text).map_err(|e| format!("{REGISTRIES_OWNED}: {e}"))?
            }
            None => Owned::default(),
        };
        Ok(Self {
            text: read_root(REGISTRIES)?,
            owned,
            backed_up: Path::new(REGISTRIES_BACKUP).exists(),
        })
    }
}

/// registries.yaml with `registry`'s entries in `existing`'s, and the entries l8s then owns: those it
/// adds, and those it wrote before, which it replaces, or removes if it writes them no longer. An
/// entry it didn't write stays, and one for `registry` unlike its own is refused; the other hosts'
/// mirror, `*`, stays as it is.
fn merged(existing: &Existing, registry: &str) -> Result<(String, Owned), String> {
    let ours_text = registries_yaml(registry);
    let ours: Value = serde_saphyr::from_str(&ours_text).map_err(|e| e.to_string())?;
    let mut file: Value = match existing
        .text
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        Some(text) => serde_saphyr::from_str(text).map_err(|e| format!("{REGISTRIES}: {e}"))?,
        None => Value::Null,
    };
    if file.is_null() {
        file = Value::Object(Map::new());
    }
    let mut owned = Owned::default();
    for section in SECTIONS {
        let wanted = ours
            .get(section)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let entries = file
            .as_object_mut()
            .ok_or_else(|| format!("{REGISTRIES} isn't a mapping"))?
            .entry(section)
            .or_insert_with(|| Value::Object(Map::new()));
        if entries.is_null() {
            *entries = Value::Object(Map::new());
        }
        let entries = entries
            .as_object_mut()
            .ok_or_else(|| format!("{REGISTRIES}'s {section} isn't a mapping"))?;
        for gone in existing.owned.section(section) {
            if !wanted.contains_key(gone) {
                entries.remove(gone);
            }
        }
        for (key, value) in wanted {
            match entries.get(&key) {
                Some(present) if !existing.owned.section(section).contains(&key) => {
                    if *present != value && key != "*" {
                        return Err(format!(
                            "{REGISTRIES} already has a {section} entry for {key}, unlike the one l8s writes for its registry: remove that entry, and l8s writes its own beside the file's others"
                        ));
                    }
                }
                _ => {
                    entries.insert(key.clone(), value);
                    owned.section_mut(section).insert(key);
                }
            }
        }
    }
    if file == ours {
        return Ok((ours_text, owned));
    }
    let text = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    Ok((format!("{text}\n"), owned))
}

/// The steps that write registries.yaml for `registry` into `existing`'s, as `merged` says: a copy
/// of the file as it was, the first time l8s changes it, then the file, and which entries l8s owns.
/// A file with entries l8s didn't write, which may hold a registry's password, and its copy, only
/// root may read.
pub fn registries_steps(existing: &Existing, registry: &str) -> Result<Vec<Step>, String> {
    let (text, owned) = merged(existing, registry)?;
    let install = |path: &str, mode: &str, bytes: Vec<u8>, shown: String| {
        let mut run = Run::root(["install", "-D", "-m", mode, "/dev/stdin", path]);
        run.stdin = Some(Input::Bytes { bytes, shown });
        Step::Run(run)
    };
    let mut steps = Vec::new();
    let others = existing.text.as_deref().filter(|before| {
        *before != text && !before.trim().is_empty() && *before != registries_yaml(registry)
    });
    if let Some(before) = others.filter(|_| !existing.backed_up) {
        steps.push(install(
            REGISTRIES_BACKUP,
            "0600",
            before.as_bytes().to_vec(),
            format!("a copy of {REGISTRIES} as it is, before l8s adds its entries"),
        ));
    }
    // Any entry but l8s's may hold a password, however the file came to hold it.
    let private = text != registries_yaml(registry);
    steps.push(install(
        REGISTRIES,
        if private { "0600" } else { "0644" },
        text.into_bytes(),
        if others.is_some() {
            format!("registries.yaml: its entries as they are, and l8s's: pull from the other hosts, then from {registry} with that CA")
        } else {
            format!("registries.yaml: pull from the other hosts, then from {registry} with that CA")
        },
    ));
    let record = serde_json::to_string(&owned).map_err(|e| e.to_string())?;
    steps.push(install(
        REGISTRIES_OWNED,
        "0644",
        format!("{record}\n").into_bytes(),
        format!("the entries of registries.yaml l8s wrote, for l8s uninstall to remove: {record}"),
    ));
    Ok(steps)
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

/// registries.yaml once `l8s uninstall` takes out the entries l8s wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unmerged {
    /// As `REGISTRIES_BACKUP` holds it, since only l8s changed it after.
    Backup,
    /// The file's other entries, as they are now.
    Text(String),
    /// Nothing: it held l8s's entries alone.
    Gone,
}

/// registries.yaml, as `text` holds it, without the entries `owned` names: `backup`, as l8s found
/// the file, if that's what's left.
pub fn unmerged(
    text: Option<&str>,
    owned: &Owned,
    backup: Option<&str>,
) -> Result<Unmerged, String> {
    // An empty section, or an empty file, is as none.
    let parsed = |text: Option<&str>,
                  path: &str,
                  strip: bool|
     -> Result<Map<String, Value>, String> {
        let mut file = match text.filter(|text| !text.trim().is_empty()) {
            Some(text) => match serde_saphyr::from_str(text).map_err(|e| format!("{path}: {e}"))? {
                Value::Object(file) => file,
                Value::Null => Map::new(),
                _ => return Err(format!("{path} isn't a mapping")),
            },
            None => Map::new(),
        };
        for section in SECTIONS {
            if let (true, Some(Value::Object(entries))) = (strip, file.get_mut(section)) {
                for key in owned.section(section) {
                    entries.remove(key);
                }
            }
            if file.get(section).is_some_and(|entries| {
                entries.is_null() || entries.as_object().is_some_and(Map::is_empty)
            }) {
                file.remove(section);
            }
        }
        Ok(file)
    };
    let left = parsed(text, REGISTRIES, true)?;
    // The backup goes back whole, so only one holding none of l8s's entries, and just what's left.
    if backup.is_some() && parsed(backup, REGISTRIES_BACKUP, false)? == left {
        return Ok(Unmerged::Backup);
    }
    if left.is_empty() {
        return Ok(Unmerged::Gone);
    }
    let text = serde_json::to_string_pretty(&left).map_err(|e| e.to_string())?;
    Ok(Unmerged::Text(format!("{text}\n")))
}

/// The steps that write registries.yaml as `unmerged` says, for root alone to read, as others'
/// entries may hold a registry's password, then remove `REGISTRIES_OWNED`, the copy, and the
/// registry's CA, which only l8s's entries name.
pub fn unmerged_steps(unmerged: &Unmerged) -> Vec<Step> {
    let mut steps = match unmerged {
        Unmerged::Backup => vec![Step::Run(Run::root([
            "mv",
            "-f",
            REGISTRIES_BACKUP,
            REGISTRIES,
        ]))],
        Unmerged::Text(text) => {
            let mut run = Run::root(["install", "-D", "-m", "0600", "/dev/stdin", REGISTRIES]);
            run.stdin = Some(Input::Bytes {
                bytes: text.clone().into_bytes(),
                shown: "registries.yaml: its entries as they are, without l8s's".to_owned(),
            });
            vec![Step::Run(run)]
        }
        Unmerged::Gone => vec![Step::Run(Run::root(["rm", "-f", REGISTRIES]))],
    };
    steps.push(Step::Run(Run::root([
        "rm",
        "-f",
        REGISTRIES_BACKUP,
        REGISTRIES_OWNED,
        REGISTRY_CA,
    ])));
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    use rustls_pki_types::pem::PemObject;
    use rustls_pki_types::{CertificateDer, ServerName, UnixTime};

    const OTHERS: &str = "mirrors:\n  docker.io:\n    endpoint:\n      - \"https://mirror.example.lan:5000\"\nconfigs:\n  \"mirror.example.lan:5000\":\n    auth:\n      username: alice\n      password: \"0123\"\n    tls:\n      insecure_skip_verify: false\n";

    fn mode(steps: &[Step], path: &str) -> Option<String> {
        steps.iter().find_map(|step| match step {
            Step::Run(Run { argv, .. }) if argv.last().map(String::as_str) == Some(path) => argv
                .iter()
                .position(|arg| arg == "-m")
                .and_then(|at| argv.get(at + 1))
                .cloned(),
            _ => None,
        })
    }

    #[test]
    fn only_root_reads_a_registries_yaml_with_others_entries_or_its_copy() {
        let existing = Existing {
            text: Some(OTHERS.to_owned()),
            ..Existing::default()
        };
        let steps = registries_steps(&existing, "server.example.lan:30050").unwrap();
        assert_eq!(mode(&steps, REGISTRIES).as_deref(), Some("0600"));
        assert_eq!(mode(&steps, REGISTRIES_BACKUP).as_deref(), Some("0600"));
        assert_eq!(mode(&steps, REGISTRIES_OWNED).as_deref(), Some("0644"));
        let fresh = registries_steps(&Existing::default(), "server.example.lan:30050").unwrap();
        assert_eq!(mode(&fresh, REGISTRIES).as_deref(), Some("0644"));
        // Run again over the file it merged, which still holds the other registry's password.
        let again = Existing {
            text: written(&steps, REGISTRIES),
            owned: serde_json::from_str(&written(&steps, REGISTRIES_OWNED).unwrap()).unwrap(),
            backed_up: true,
        };
        let steps = registries_steps(&again, "server.example.lan:30050").unwrap();
        assert_eq!(mode(&steps, REGISTRIES).as_deref(), Some("0600"));
    }

    fn written(steps: &[Step], path: &str) -> Option<String> {
        steps.iter().find_map(|step| match step {
            Step::Run(Run {
                argv,
                stdin: Some(Input::Bytes { bytes, .. }),
                ..
            }) if argv.last().map(String::as_str) == Some(path) => {
                Some(String::from_utf8(bytes.clone()).unwrap())
            }
            _ => None,
        })
    }

    #[test]
    fn l8s_adds_its_entries_to_a_registries_yaml_already_there_and_keeps_a_copy() {
        let existing = Existing {
            text: Some(OTHERS.to_owned()),
            ..Existing::default()
        };
        let steps = registries_steps(&existing, "server.example.lan:30050").unwrap();
        assert_eq!(written(&steps, REGISTRIES_BACKUP).unwrap(), OTHERS);
        let merged = written(&steps, REGISTRIES).unwrap();
        let parsed: Value = serde_saphyr::from_str(&merged).unwrap();
        let before: Value = serde_saphyr::from_str(OTHERS).unwrap();
        assert_eq!(
            parsed["mirrors"]["docker.io"],
            before["mirrors"]["docker.io"]
        );
        assert_eq!(
            parsed["configs"]["mirror.example.lan:5000"],
            before["configs"]["mirror.example.lan:5000"]
        );
        assert_eq!(
            parsed["configs"]["mirror.example.lan:5000"]["auth"]["password"],
            "0123"
        );
        assert_eq!(
            crate::join::registry_of(&merged).unwrap(),
            "server.example.lan:30050"
        );
        assert_eq!(
            written(&steps, REGISTRIES_OWNED).unwrap(),
            "{\"mirrors\":[\"*\",\"server.example.lan:30050\"],\"configs\":[\"server.example.lan:30050\"]}\n"
        );
        let again = Existing {
            text: Some(merged.clone()),
            owned: serde_json::from_str(&written(&steps, REGISTRIES_OWNED).unwrap()).unwrap(),
            backed_up: true,
        };
        let steps = registries_steps(&again, "server.example.lan:30050").unwrap();
        assert_eq!(written(&steps, REGISTRIES).unwrap(), merged);
        assert_eq!(written(&steps, REGISTRIES_BACKUP), None);
    }

    #[test]
    fn l8s_keeps_another_mirror_for_every_registry_and_refuses_to_replace_an_entry_it_didn_t_write()
    {
        let theirs = "mirrors:\n  \"*\":\n    endpoint: [\"https://mirror.example.lan:5000\"]\n";
        let existing = Existing {
            text: Some(theirs.to_owned()),
            ..Existing::default()
        };
        let (merged, owned) = merged(&existing, "server.example.lan:30050").unwrap();
        let parsed: Value = serde_saphyr::from_str(&merged).unwrap();
        assert_eq!(
            parsed["mirrors"]["*"]["endpoint"][0],
            "https://mirror.example.lan:5000"
        );
        assert!(!owned.mirrors.contains("*"));
        let unlike = "configs:\n  \"server.example.lan:30050\":\n    tls:\n      insecure_skip_verify: true\n";
        let refused = super::merged(
            &Existing {
                text: Some(unlike.to_owned()),
                ..Existing::default()
            },
            "server.example.lan:30050",
        )
        .unwrap_err();
        assert!(refused.contains("remove that entry"), "{refused}");
    }

    #[test]
    fn l8s_replaces_the_entries_it_wrote_for_an_older_address_and_writes_its_own_file_as_it_was() {
        let old = registries_yaml("192.0.2.10:30050");
        let owned: Owned = serde_json::from_str(
            "{\"mirrors\":[\"*\",\"192.0.2.10:30050\"],\"configs\":[\"192.0.2.10:30050\"]}",
        )
        .unwrap();
        let existing = Existing {
            text: Some(old.clone()),
            owned,
            backed_up: false,
        };
        let steps = registries_steps(&existing, "server.example.lan:30050").unwrap();
        assert_eq!(
            written(&steps, REGISTRIES).unwrap(),
            registries_yaml("server.example.lan:30050")
        );
        let unchanged = Existing {
            text: Some(registries_yaml("server.example.lan:30050")),
            ..Existing::default()
        };
        let steps = registries_steps(&unchanged, "server.example.lan:30050").unwrap();
        assert_eq!(written(&steps, REGISTRIES_BACKUP), None);
        assert_eq!(
            written(&steps, REGISTRIES).unwrap(),
            registries_yaml("server.example.lan:30050")
        );
    }

    #[test]
    fn a_backup_holding_l8s_s_own_entries_is_never_restored() {
        // Installed with the registry at A, then B, then A again: the second install backed up
        // A's entries, which are l8s's again now.
        let a = "mirrors:\n  \"*\": {}\n  192.0.2.10:30050:\n    endpoint: [\"https://192.0.2.10:30050\"]\nconfigs:\n  192.0.2.10:30050:\n    tls: {ca_file: /etc/rancher/k3s/l8s-registry-ca.crt}\n";
        let owned = Owned {
            mirrors: ["*".to_owned(), "192.0.2.10:30050".to_owned()].into(),
            configs: ["192.0.2.10:30050".to_owned()].into(),
        };
        assert!(matches!(
            unmerged(Some(a), &owned, Some(a)).unwrap(),
            Unmerged::Gone
        ));
        // A backup as l8s found the file, without its entries, still goes back.
        let theirs = "mirrors:\n  docker.io: {endpoint: [\"https://mirror.example\"]}\n";
        let merged = format!("{theirs}{}", a.trim_start_matches("mirrors:\n"));
        assert!(matches!(
            unmerged(Some(&merged), &owned, Some(theirs)).unwrap(),
            Unmerged::Backup
        ));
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
