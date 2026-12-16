//! Before Helm's upgrade downloads models: what the download fetches, and whether the models fit
//! their volume and the disk under it, and Lemonade's memory request a Node.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use k8s_openapi::api::core::v1::{Node, PersistentVolumeClaim};
use kube::api::ListParams;
use kube::{Api, Client};
use serde_json::Value;

use crate::config::Settings;
use crate::models;
use crate::plan::{Run, bytes, memory_fix};
use crate::progress;

/// Where K3s's local-path storage, which l8s install sets up, keeps a volume's files.
pub const K3S_STORAGE: &str = "/var/lib/rancher/k3s/storage";

/// Helm's upgrade, rendered against the cluster without changing it, and the directory whose
/// disk the models' volume takes, where l8s knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fits {
    pub dry_run: Run,
    pub disk: Option<PathBuf>,
}

impl Fits {
    /// The check before `upgrade`, Helm's upgrade of the release; `disk` as for `Fits`.
    pub fn before(upgrade: &Run, disk: Option<PathBuf>) -> Self {
        let mut dry_run = upgrade.clone();
        dry_run
            .argv
            .extend(["--dry-run=server", "-o", "json"].map(str::to_owned));
        Self { dry_run, disk }
    }
}

impl fmt::Display for Fits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}, then say what the download fetches, and stop unless the models' files fit the models' volume",
            self.dry_run
        )?;
        if let Some(disk) = &self.disk {
            write!(f, " and the free disk under {}, as df says", disk.display())?;
        }
        write!(
            f,
            ", and Lemonade's memory request fits a Node's allocatable memory"
        )
    }
}

/// A model the release declares, and its files' size in MiB, where the catalog or values give it.
#[derive(Debug, PartialEq, Eq)]
pub struct Declared {
    pub name: String,
    pub mib: Option<u64>,
}

/// The models `values` declare, each a catalog name, sized by `catalog`, or a full entry with its
/// `weightsMiB`.
pub fn declared(values: &Value, catalog: &models::Catalog) -> Vec<Declared> {
    values
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|model| match model {
            Value::String(name) => Some(Declared {
                name: name.clone(),
                mib: catalog
                    .models
                    .iter()
                    .find(|m| &m.name == name)
                    .map(|m| m.weights),
            }),
            Value::Object(entry) => Some(Declared {
                name: entry.get("name")?.as_str()?.to_owned(),
                mib: entry.get("weightsMiB").and_then(Value::as_u64),
            }),
            _ => None,
        })
        .collect()
}

/// What the download fetches: each model, its size, and the total, of those whose size is known.
pub fn fetch_line(models: &[Declared]) -> String {
    if models.is_empty() {
        return "the release declares no models, so the download fetches none".to_owned();
    }
    let each: Vec<String> = models
        .iter()
        .map(|m| match m.mib {
            Some(mib) => format!("{} {}", m.name, progress::bytes(mib << 20)),
            None => format!("{}, its size unknown", m.name),
        })
        .collect();
    let total: u64 = models.iter().filter_map(|m| m.mib).sum();
    format!(
        "the download fetches the files of {}, {} in all, less any the models' volume holds already",
        each.join("; "),
        progress::bytes(total << 20)
    )
}

/// Lemonade's Deployments in `manifests`, Helm's rendered objects, with what each pod requests of
/// memory, in bytes.
pub fn lemonade_requests(manifests: &[Value]) -> Vec<(String, f64)> {
    manifests
        .iter()
        .filter(|m| m.get("kind").and_then(Value::as_str) == Some("Deployment"))
        .filter(|m| {
            m.pointer("/metadata/labels/app.kubernetes.io~1component")
                .and_then(Value::as_str)
                == Some("lemonade")
        })
        .filter_map(|m| {
            let name = m.pointer("/metadata/name")?.as_str()?.to_owned();
            let requested: f64 = m
                .pointer("/spec/template/spec/containers")?
                .as_array()?
                .iter()
                .filter_map(|c| c.pointer("/resources/requests/memory")?.as_str())
                .filter_map(bytes)
                .sum();
            (requested > 0.0).then_some((name, requested))
        })
        .collect()
}

/// The models' volume's size in `manifests`, Helm's rendered objects, for release `release`.
pub fn volume_request(manifests: &[Value], release: &str) -> Option<f64> {
    let name = format!("{release}-models");
    manifests
        .iter()
        .find(|m| {
            m.get("kind").and_then(Value::as_str) == Some("PersistentVolumeClaim")
                && m.pointer("/metadata/name").and_then(Value::as_str) == Some(&name)
        })?
        .pointer("/spec/resources/requests/storage")?
        .as_str()
        .and_then(bytes)
}

/// The free bytes on the disk under `path`, or under the nearest directory above it that exists,
/// as `df -Pk` says.
pub fn free_disk(path: &Path) -> Result<u64, String> {
    let existing = path
        .ancestors()
        .find(|p| p.exists())
        .ok_or_else(|| format!("no directory above {} exists", path.display()))?;
    let output = Command::new("df")
        .args(["-Pk"])
        .arg(existing)
        .output()
        .map_err(|e| format!("df: {e}"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .nth(1)
        .and_then(|line| line.split_whitespace().nth(3))
        .and_then(|kib| kib.parse::<u64>().ok())
        .map(|kib| kib << 10)
        .ok_or_else(|| {
            format!(
                "df -Pk {} said: {}",
                existing.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            )
        })
}

/// A quantity's `bytes`, as `progress::bytes` says them.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn shown(bytes: f64) -> String {
    progress::bytes(bytes as u64)
}

/// Helm's rendered objects, from its release, `json`, which `helm upgrade -o json` prints, hooks
/// included, and the values it renders them with.
pub fn rendered(json: &[u8]) -> Result<(Vec<Value>, Value), String> {
    let release: Value =
        serde_json::from_slice(json).map_err(|e| format!("reading Helm's release: {e}"))?;
    let texts = std::iter::once(release.get("manifest"))
        .chain(
            release
                .get("hooks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|hook| hook.get("manifest")),
        )
        .flatten()
        .filter_map(Value::as_str);
    let mut manifests = Vec::new();
    for text in texts {
        manifests.extend(
            serde_saphyr::from_multiple::<Value>(text)
                .map_err(|e| format!("reading Helm's rendered objects: {e}"))?
                .into_iter()
                .filter(|m| !m.is_null()),
        );
    }
    Ok((
        manifests,
        release.get("config").cloned().unwrap_or(Value::Null),
    ))
}

impl Fits {
    /// Says what the download fetches, and refuses models past their volume or the disk under it,
    /// or a memory request past every Node's, saying what each needs and has.
    pub async fn check(&self, client: Client, settings: &Settings) -> Result<(), String> {
        let (program, args) = self.dry_run.argv.split_first().ok_or("no helm")?;
        let output = Command::new(program)
            .args(args)
            .output()
            .map_err(|e| format!("{program}: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "{} failed: {}",
                self.dry_run,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let (manifests, values) = rendered(&output.stdout)?;
        let declared = declared(&values, &models::catalog(settings)?);
        eprintln!("l8s: {}", fetch_line(&declared));
        let total = declared.iter().filter_map(|m| m.mib).sum::<u64>() << 20;
        self.check_disk(client.clone(), settings, &manifests, total)
            .await?;
        let nodes = Api::<Node>::all(client)
            .list(&ListParams::default())
            .await
            .map_err(|e| format!("listing Nodes: {e}"))?
            .items;
        let largest = nodes
            .iter()
            .filter_map(|n| bytes(&n.status.as_ref()?.allocatable.as_ref()?.get("memory")?.0))
            .reduce(f64::max);
        let requests = lemonade_requests(&manifests);
        if requests.is_empty() {
            eprintln!(
                "l8s: Lemonade's pod requests no memory, as without the gateway or a memory request in values, so l8s has none to check"
            );
        }
        for (name, requested) in requests {
            match largest {
                Some(largest) if requested > largest => {
                    return Err(format!(
                        "{name}'s pod requests {} of memory, more than any Node's allocatable memory, {}: {}",
                        shown(requested),
                        shown(largest),
                        memory_fix(&nodes)
                    ));
                }
                Some(largest) => eprintln!(
                    "l8s: {name}'s pod requests {} of memory; the largest Node allocates {}",
                    shown(requested),
                    shown(largest)
                ),
                None => eprintln!(
                    "l8s: {name}'s pod requests {} of memory; no Node says what it allocates",
                    shown(requested)
                ),
            }
        }
        Ok(())
    }

    /// Refuses `total` bytes of models past the models' volume, the one there or the one in
    /// `manifests`, or past the free disk under `disk` before the volume exists.
    async fn check_disk(
        &self,
        client: Client,
        settings: &Settings,
        manifests: &[Value],
        total: u64,
    ) -> Result<(), String> {
        let claims: Api<PersistentVolumeClaim> = Api::namespaced(client, &settings.namespace);
        let existing = claims
            .get_opt(&format!("{}-models", settings.release))
            .await
            .map_err(|e| format!("reading the models' volume: {e}"))?;
        let volume = existing
            .as_ref()
            .and_then(|c| c.status.as_ref()?.capacity.as_ref()?.get("storage"))
            .and_then(|q| bytes(&q.0))
            .or_else(|| volume_request(manifests, &settings.release));
        #[allow(clippy::cast_precision_loss)]
        if let Some(volume) = volume
            && total as f64 > volume
        {
            return Err(format!(
                "the models take {}, more than the models' volume, {}: declare fewer models, or on a new install, a larger storage.size",
                progress::bytes(total),
                shown(volume)
            ));
        }
        let Some(disk) = &self.disk else {
            eprintln!(
                "l8s: the cluster doesn't report the free disk under the models' volume, so l8s can't check it"
            );
            return Ok(());
        };
        let free = free_disk(disk)?;
        if existing.is_none() && total > free {
            return Err(format!(
                "the models take {}, and the disk under {} has {} free: free some there, or declare fewer models",
                progress::bytes(total),
                disk.display(),
                progress::bytes(free)
            ));
        }
        eprintln!(
            "l8s: the disk under {} has {} free",
            disk.display(),
            progress::bytes(free)
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Dirs, File, Flags};
    use crate::test_support::FORK;

    fn chart() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes")
    }

    #[test]
    fn the_download_names_each_model_its_size_and_the_total() {
        let settings = Settings::resolve(
            Flags {
                chart: Some(chart().display().to_string()),
                ..Flags::default()
            },
            File::default(),
            Dirs {
                config: PathBuf::new(),
                cache: PathBuf::new(),
            },
        );
        let catalog = models::catalog(&settings).unwrap();
        let values = serde_json::json!({"models": [
            "Whisper-Tiny",
            "Qwen3-1.7B-GGUF",
            {"name": "Mine-GGUF", "recipe": "llamacpp", "weightsMiB": 365},
            "Not-In-The-Catalog"
        ]});
        assert_eq!(
            fetch_line(&declared(&values, &catalog)),
            "the download fetches the files of Whisper-Tiny 75.0 MiB; Qwen3-1.7B-GGUF 1008.0 MiB; Mine-GGUF 365.0 MiB; Not-In-The-Catalog, its size unknown, 1.4 GiB in all, less any the models' volume holds already"
        );
        assert_eq!(
            fetch_line(&[]),
            "the release declares no models, so the download fetches none"
        );
    }

    /// The chart's objects as Helm renders them for a CPU install of a catalog model, with `set`.
    #[cfg(unix)]
    fn rendered(set: &[&str]) -> Vec<Value> {
        let output = {
            let _fork = FORK.lock().unwrap();
            Command::new("helm")
                .args(["template", "lemonade"])
                .arg(chart())
                .args([
                    "--kube-version",
                    "1.36.0",
                    "--set",
                    "gateway.apiServer.cidrs={192.0.2.1/32}",
                    "--set",
                    "gateway.apiServer.ports={6443}",
                    "--set-json",
                    r#"models=["Qwen3-4B-Instruct-2507-GGUF"]"#,
                    "--set",
                    "backend=cpu",
                    "--set-json",
                    r#"devices={"amd.com/gpu":0}"#,
                    "--set",
                    "gateway.image=l8s-gateway:test",
                    "--set",
                    "node=host-1",
                ])
                .args(set)
                .output()
                .unwrap()
        };
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_saphyr::from_multiple::<Value>(&String::from_utf8(output.stdout).unwrap())
            .unwrap()
            .into_iter()
            .filter(|m| !m.is_null())
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn lemonade_s_memory_request_and_the_volume_come_from_the_chart_as_helm_renders_it() {
        let manifests = rendered(&[]);
        let requests = lemonade_requests(&manifests);
        let [(name, requested)] = requests.as_slice() else {
            panic!("{requests:?}")
        };
        assert_eq!(name, "lemonade");
        // What templates/deployment.yaml requests of Lemonade's pod before its engines register.
        assert_eq!(*requested, 544.0 * 1024.0 * 1024.0);
        assert_eq!(
            volume_request(&manifests, "lemonade"),
            Some(100.0 * 1024f64.powi(3))
        );
        assert_eq!(volume_request(&manifests, "other"), None);
        let set = rendered(&[
            "--set",
            "resources.requests.memory=3Gi",
            "--set",
            "storage.size=20Gi",
        ]);
        assert_eq!(
            lemonade_requests(&set),
            // Lemonade's own 3 GiB, and its pod's other container's 32 MiB.
            vec![(
                "lemonade".to_owned(),
                3.0 * 1024f64.powi(3) + 32.0 * 1024f64.powi(2)
            )]
        );
        assert_eq!(
            volume_request(&set, "lemonade"),
            Some(20.0 * 1024f64.powi(3))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn df_says_the_free_disk_under_the_nearest_directory_that_exists() {
        let free = {
            let _fork = FORK.lock().unwrap();
            free_disk(Path::new("/tmp/l8s-no-such-directory/below")).unwrap()
        };
        assert!(free > 0);
    }
}
