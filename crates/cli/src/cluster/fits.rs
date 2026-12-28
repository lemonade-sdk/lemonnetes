//! Before Helm's upgrade downloads models: what the download fetches, and whether the models fit
//! their volume and the disk under it, and Lemonade's memory request a Node.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use k8s_openapi::api::core::v1::{Node, NodeSelectorRequirement, PersistentVolumeClaim, PodSpec};
use k8s_openapi::api::storage::v1::StorageClass;
use kube::api::ListParams;
use kube::{Api, Client};
use serde_json::Value;

use crate::cluster::helm::helm_output;
use crate::cmd::models;
use crate::config::Settings;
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
            write!(
                f,
                " and, for a new volume on local-path storage, the free disk under {}, as df says",
                disk.display()
            )?;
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

/// What the download fetches: each model, its size, and `total`, what the files of those whose
/// size is known take, each file once.
pub fn fetch_line(models: &[Declared], total: Taken) -> String {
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
    format!(
        "the download fetches the files of {}, {}{} in all, less any the models' volume holds already",
        each.join("; "),
        if total.at_most.is_some() {
            "up to "
        } else {
            ""
        },
        progress::bytes(total.bytes)
    )
}

/// Lemonade's Deployments in `manifests`, Helm's rendered objects, with what each pod requests of
/// memory once its engines register, in bytes: its `lemonade` container at the memory its
/// `ConfigMap` names, which control resizes it to in place, where that's more than it starts at;
/// and its pod's spec, which says where it may run.
pub fn lemonade_requests(manifests: &[Value]) -> Vec<(String, f64, PodSpec)> {
    let resized = |config_map: &str| {
        manifests
            .iter()
            .find(|m| {
                m.get("kind").and_then(Value::as_str) == Some("ConfigMap")
                    && m.pointer("/metadata/name").and_then(Value::as_str) == Some(config_map)
            })?
            .pointer("/metadata/annotations/l8s.lemonade-server.ai~1memory-mib")?
            .as_str()?
            .parse::<f64>()
            .ok()
            .map(|mib| mib * 1024.0 * 1024.0)
    };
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
            let engines = m
                .pointer("/spec/template/spec/volumes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.pointer("/configMap/name")?.as_str())
                .find_map(resized);
            let requested: f64 = m
                .pointer("/spec/template/spec/containers")?
                .as_array()?
                .iter()
                .filter_map(|c| {
                    // Kubernetes takes a memory limit alone as the request too.
                    let request = c
                        .pointer("/resources/requests/memory")
                        .or_else(|| c.pointer("/resources/limits/memory"))
                        // A quantity given as a number of bytes renders unquoted.
                        .and_then(|q| q.as_str().map_or_else(|| q.as_f64(), bytes))?;
                    Some(match engines {
                        Some(engines)
                            if c.get("name").and_then(Value::as_str) == Some("lemonade") =>
                        {
                            request.max(engines)
                        }
                        _ => request,
                    })
                })
                .sum();
            let pod = serde_json::from_value(m.pointer("/spec/template/spec")?.clone()).ok()?;
            (requested > 0.0).then_some((name, requested, pod))
        })
        .collect()
}

/// Whether `pod` may run on `node`, by its `nodeSelector` and its required node affinity, as the
/// scheduler reads them.
pub fn may_run_on(pod: &PodSpec, node: &Node) -> bool {
    let labels = node.metadata.labels.clone().unwrap_or_default();
    let selected = pod
        .node_selector
        .iter()
        .flatten()
        .all(|(key, value)| labels.get(key) == Some(value));
    let required = pod
        .affinity
        .as_ref()
        .and_then(|a| a.node_affinity.as_ref())
        .and_then(|a| {
            a.required_during_scheduling_ignored_during_execution
                .as_ref()
        });
    selected
        && required.is_none_or(|required| {
            // A Node takes the pod if it meets every requirement of any one term; a term with none, no Node.
            required.node_selector_terms.iter().any(|term| {
                let expressions = term.match_expressions.as_deref().unwrap_or_default();
                let fields = term.match_fields.as_deref().unwrap_or_default();
                !(expressions.is_empty() && fields.is_empty())
                    && expressions
                        .iter()
                        .all(|r| holds(r, labels.get(&r.key).map(String::as_str)))
                    && fields.iter().all(|r| {
                        holds(
                            r,
                            (r.key == "metadata.name")
                                .then_some(node.metadata.name.as_deref())
                                .flatten(),
                        )
                    })
            })
        })
}

/// Whether a node selector requirement holds of `value`, its key's value on a Node, if it has one.
fn holds(requirement: &NodeSelectorRequirement, value: Option<&str>) -> bool {
    let values = requirement.values.as_deref().unwrap_or_default();
    let compared = |ordering| {
        let number = |v: &str| v.parse::<i64>().ok();
        matches!((value.and_then(number), values.first().and_then(|v| number(v))), (Some(v), Some(w)) if v.cmp(&w) == ordering)
    };
    match requirement.operator.as_str() {
        "In" => value.is_some_and(|v| values.iter().any(|w| w == v)),
        "NotIn" => !value.is_some_and(|v| values.iter().any(|w| w == v)),
        "Exists" => value.is_some(),
        "DoesNotExist" => value.is_none(),
        "Gt" => compared(std::cmp::Ordering::Greater),
        "Lt" => compared(std::cmp::Ordering::Less),
        _ => false,
    }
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
        .pointer("/spec/resources/requests/storage")
        // A size in bytes renders unquoted, so YAML reads a number.
        .and_then(|q| q.as_str().map_or_else(|| q.as_f64(), bytes))
}

/// The free bytes on the disk under `path`, or under the nearest directory above it that exists,
/// as `df -Pk` says: the field before its capacity's percent, so a source or mount point with
/// spaces doesn't shift it.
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
    let words: Vec<&str> = text
        .lines()
        .nth(1)
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    words
        .iter()
        .position(|w| w.strip_suffix('%').is_some_and(|n| n.parse::<u8>().is_ok()))
        .and_then(|capacity| words.get(capacity.checked_sub(1)?))
        .and_then(|kib| kib.parse::<u64>().ok())
        .map(|kib| kib << 10)
        .ok_or_else(|| {
            format!(
                "df -Pk {} said: {}{}",
                existing.display(),
                text.trim(),
                String::from_utf8_lossy(&output.stderr).trim()
            )
        })
}

/// Why a count of files models share in part is at most what they take.
const TWICE: &str = "some of them share files that l8s can't size apart and counts twice";
/// Why a count of files that a model naming no source shares with one naming its source is at most
/// what they take.
const AUTO: &str = "default_model_source auto lets Lemonade fetch a model that names no source from Hugging Face or ModelScope, whose caches differ";
/// Why a count of the files a volume keeps of models replaced in part is at most what they take.
const FREED: &str = "the download deletes some of a replaced model's files before it fetches the rest, which l8s can't size apart";
/// Why a count of the files an upgrade adds to a volume already in use is at most what it adds.
const HELD: &str = "the volume may hold some of their files already, from an earlier revision or a failed download";

/// Provisioners whose volumes are block devices or images of the size asked for, so files can't
/// outgrow it; others, such as local-path and hostPath storage, keep files on a Node's disk past it.
const ENFORCED: [&str; 11] = [
    "ebs.csi.aws.com",
    "kubernetes.io/aws-ebs",
    "pd.csi.storage.gke.io",
    "kubernetes.io/gce-pd",
    "disk.csi.azure.com",
    "kubernetes.io/azure-disk",
    "driver.longhorn.io",
    "topolvm.io",
    "topolvm.cybozu.com",
    "rbd.csi.ceph.com",
    "kubernetes.io/rbd",
];

/// What `total` bytes of models, beside `kept` bytes of the last deployed revision's files, which
/// the download deletes only at the next upgrade, mean for a models' volume of `volume` bytes,
/// whose storage class's provisioner is `provisioner`, where l8s could read it: a refusal where the
/// provisioner holds a volume to its size, else a note where they outgrow it.
pub fn volume_verdict(
    total: Taken,
    kept: Taken,
    volume: f64,
    provisioner: Option<&str>,
) -> Result<Option<String>, String> {
    #[allow(clippy::cast_precision_loss)]
    if (total.bytes + kept.bytes) as f64 <= volume {
        return Ok(None);
    }
    let at_most = total.at_most.or(kept.at_most);
    let up_to = if at_most.is_some() { "up to " } else { "" };
    let (fix, total) = if kept.bytes == 0 {
        ("declare fewer models", progress::bytes(total.bytes))
    } else {
        (
            "upgrade first without the models this replaces, so the next upgrade deletes their files before it downloads",
            format!(
                "{}, and the volume keeps {} of the last deployed revision's files while the download runs",
                progress::bytes(total.bytes),
                progress::bytes(kept.bytes)
            ),
        )
    };
    let volume = shown(volume);
    match provisioner {
        Some(p) if ENFORCED.contains(&p) && at_most.is_none() => Err(format!(
            "the models take {total}, more than the models' volume, {volume}, which {p} holds it to: {fix}, or give the volume more, where its storage class lets it grow"
        )),
        Some(p) if let Some(why) = at_most.filter(|_| ENFORCED.contains(&p)) => Ok(Some(format!(
            "the models take up to {total}, more than the models' volume, {volume}, which {p} holds it to; {why}, so l8s doesn't refuse them. If the download runs out of room: {fix}, or give the volume more"
        ))),
        Some(p) => Ok(Some(format!(
            "the models take {up_to}{total}, more than the models' volume asks for, {volume}; {p} isn't one l8s knows holds a volume to its size, as local-path and hostPath storage don't, so the disk under it decides"
        ))),
        None => Ok(Some(format!(
            "the models take {up_to}{total}, more than the models' volume asks for, {volume}; l8s can't read whether its storage class holds it to that"
        ))),
    }
}

/// `disk`, where K3s's local-path storage keeps volumes on the K3s l8s installed here, if the
/// models' volume is local-path's, by its storage class's `provisioner`; another, such as Longhorn
/// or Ceph's, keeps it elsewhere.
pub fn local_disk<'a>(disk: Option<&'a Path>, provisioner: Option<&str>) -> Option<&'a Path> {
    disk.filter(|_| provisioner == Some("rancher.io/local-path"))
}

/// What the disk under `disk`, with `free` bytes, says of the models: `adding` bytes the upgrade
/// adds, where l8s knows what the volume holds; a refusal where they don't fit, unless that's only
/// at most what it adds.
pub fn disk_verdict(disk: &Path, free: u64, adding: Option<Taken>) -> Result<String, String> {
    let shown_free = progress::bytes(free);
    match adding {
        Some(adding) if adding.bytes > free && adding.at_most.is_none() => Err(format!(
            "the models this adds take {}, and the disk under {} has {shown_free} free: free some there, or declare fewer models",
            progress::bytes(adding.bytes),
            disk.display()
        )),
        Some(Taken {
            bytes,
            at_most: Some(why),
        }) if bytes > free => Ok(format!(
            "the models this adds take up to {}, and the disk under {} has {shown_free} free; {why}, so l8s doesn't refuse them",
            progress::bytes(bytes),
            disk.display()
        )),
        Some(adding) => Ok(format!(
            "the models this adds take {}{}, and the disk under {} has {shown_free} free",
            if adding.at_most.is_some() {
                "up to "
            } else {
                ""
            },
            progress::bytes(adding.bytes),
            disk.display()
        )),
        None => Ok(format!(
            "the disk under {} has {shown_free} free; the models' volume is there from a release l8s can't read, so l8s can't tell what it holds",
            disk.display()
        )),
    }
}

/// What Lemonade's pods' memory `requests`, in bytes, mean for `nodes`, the cluster's, where l8s
/// could list them: a refusal for a pod that no Node it may run on holds in its allocatable
/// memory, else a note each.
pub fn memory_verdict(
    requests: &[(String, f64, PodSpec)],
    nodes: Result<&[Node], String>,
) -> Result<Vec<String>, String> {
    if requests.is_empty() {
        return Ok(vec!["Lemonade's pod requests no memory, as without the gateway or a memory request in values, so l8s has none to check".to_owned()]);
    }
    let nodes = match nodes {
        Ok(nodes) => nodes,
        Err(e) => {
            return Ok(vec![format!(
                "l8s can't list Nodes, so it doesn't check Lemonade's memory request against them: {e}"
            )]);
        }
    };
    let mut said = Vec::new();
    for (name, requested, pod) in requests {
        let eligible: Vec<&Node> = nodes.iter().filter(|n| may_run_on(pod, n)).collect();
        let largest = eligible
            .iter()
            .filter_map(|n| bytes(&n.status.as_ref()?.allocatable.as_ref()?.get("memory")?.0))
            .reduce(f64::max);
        match largest {
            Some(largest) if *requested > largest => {
                return Err(format!(
                    "{name}'s pod requests {} of memory, more than the allocatable memory of any Node it may run on, {}: {}",
                    shown(*requested),
                    shown(largest),
                    memory_fix(nodes)
                ));
            }
            Some(largest) => said.push(format!(
                "{name}'s pod requests {} of memory; the largest Node it may run on allocates {}",
                shown(*requested),
                shown(largest)
            )),
            None if eligible.is_empty() => said.push(format!(
                "{name}'s pod requests {} of memory; it may run on no Node l8s lists",
                shown(*requested)
            )),
            None => said.push(format!(
                "{name}'s pod requests {} of memory; no Node it may run on says what it allocates",
                shown(*requested)
            )),
        }
    }
    Ok(said)
}

/// A quantity's `bytes`, as `progress::bytes` says them.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn shown(bytes: f64) -> String {
    progress::bytes(bytes as u64)
}

/// Helm's rendered objects, from its release, `json`, which `helm upgrade -o json` and `helm
/// status -o json` print, hooks included, and the values it renders them with.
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
    let mut values = release
        .get("config")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    // Helm's config holds only what was set; a list left unset is the chart's whole.
    if let Some(set) = values.as_object_mut()
        && !set.contains_key("models")
        && let Some(models) = release.pointer("/chart/values/models")
    {
        set.insert("models".to_owned(), models.clone());
    }
    Ok((manifests, values))
}

/// A model as the download registers it with Lemonade, from the `ConfigMap`s it reads.
struct Registration {
    /// Where Lemonade downloads it from, which keeps its files in a cache directory of its own.
    source: String,
    /// What Lemonade compares to tell a changed registration under the same name.
    recipe_and_checkpoints: (Value, Value),
    /// Each checkpoint role's repository, pinned revision, and `sha256sum` lines.
    roles: BTreeMap<String, (String, String, Vec<String>)>,
    /// Whether an engine of the gateway's registers its files under a name of its own.
    served: bool,
}

impl Registration {
    /// Each pinned file, by its source, repository, path, SHA-256, and the revision its checkpoint
    /// pins.
    fn files(&self) -> BTreeSet<String> {
        let source = &self.source;
        let mut held: BTreeSet<String> = self
            .roles
            .values()
            .flat_map(|(repository, revision, pins)| {
                pins.iter()
                    .map(move |pin| format!("{source}\n{repository}\n{pin}\n{revision}"))
            })
            .collect();
        // A model with no pins, which the chart refuses, still counts as files of its own.
        if held.is_empty() {
            held.insert(self.recipe_and_checkpoints.1.to_string());
        }
        held
    }
}

/// Each model in `manifests`, Helm's rendered objects, by its name, as the catalog or values
/// resolve it, from the download's `ConfigMap`: its engines are the ones the download's Lemonade
/// registers, where a host's Lemonade, with hostKinds, registers others.
fn registrations(manifests: &[Value]) -> BTreeMap<String, Registration> {
    let mut registrations = BTreeMap::new();
    for data in manifests
        .iter()
        .filter(|m| m.get("kind").and_then(Value::as_str) == Some("ConfigMap"))
        .filter_map(|m| m.get("data")?.as_object())
        .filter(|data| data.contains_key("download.json"))
    {
        let served: BTreeSet<&str> = data
            .get("engines.txt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_whitespace().nth(2))
            .collect();
        let default = data
            .get("download.json")
            .and_then(Value::as_str)
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .and_then(|settings| Some(settings.get("default_model_source")?.as_str()?.to_owned()));
        for (key, text) in data {
            let Some(index) = key
                .strip_prefix("model-")
                .and_then(|k| k.strip_suffix(".json"))
            else {
                continue;
            };
            let Some(model) = text
                .as_str()
                .and_then(|t| serde_json::from_str::<Value>(t).ok())
            else {
                continue;
            };
            let Some(name) = model.get("model_name").and_then(Value::as_str) else {
                continue;
            };
            let checkpoints = model.get("checkpoints").cloned().unwrap_or(Value::Null);
            // By any of Lemonade's names for a source, as the download's repositories() reads it.
            let source = model
                .get("source")
                .and_then(Value::as_str)
                .or(default.as_deref())
                .filter(|source| !source.is_empty())
                .unwrap_or("huggingface")
                .to_lowercase();
            let source = match source.as_str() {
                "hf" => "huggingface".to_owned(),
                "ms" => "modelscope".to_owned(),
                _ => source,
            };
            let roles = checkpoints
                .as_object()
                .into_iter()
                .flatten()
                .map(|(role, checkpoint)| {
                    let read = |kind: &str| {
                        data.get(&format!("model-{index}-{role}.{kind}"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    };
                    let repository = checkpoint.as_str().unwrap_or_default().split(':').next();
                    (
                        role.clone(),
                        (
                            repository.unwrap_or_default().to_owned(),
                            read("revision").trim().to_owned(),
                            read("sha256").lines().map(str::to_owned).collect(),
                        ),
                    )
                })
                .collect();
            registrations
                .entry(name.strip_prefix("user.").unwrap_or(name).to_owned())
                .or_insert(Registration {
                    source,
                    recipe_and_checkpoints: (
                        model.get("recipe").cloned().unwrap_or(Value::Null),
                        checkpoints,
                    ),
                    roles,
                    served: served.contains(name),
                });
        }
    }
    registrations
}

/// Each model's files in `manifests`, Helm's rendered objects, by its name. Models that name the
/// same file share it on the volume.
pub fn files(manifests: &[Value]) -> BTreeMap<String, BTreeSet<String>> {
    registrations(manifests)
        .into_iter()
        .map(|(name, registration)| (name, registration.files()))
        .collect()
}

/// The files of `before`'s models that the download deletes before it imports `now`'s: those of a
/// model `now` declares under the same name with another recipe or checkpoints, which Lemonade's
/// delete removes, unless another of `before`'s models, or an engine, uses them, or the download
/// moves them aside first.
fn freed(
    before: &BTreeMap<String, Registration>,
    now: &BTreeMap<String, Registration>,
) -> BTreeSet<String> {
    let mut freed = BTreeSet::new();
    for (name, old) in before {
        let Some(new) = now.get(name) else {
            continue;
        };
        if old.recipe_and_checkpoints == new.recipe_and_checkpoints {
            continue;
        }
        let files: Vec<(&String, &String, &String)> = old
            .roles
            .values()
            .flat_map(|(repository, revision, pins)| {
                pins.iter().map(move |pin| (repository, revision, pin))
            })
            .collect();
        // The download checks each role's new pins in its old snapshot: another pinned revision
        // moves the old repository aside whole, and a pinned path whose file differs, that file.
        let mut moved: BTreeSet<(&String, &String, &String)> = BTreeSet::new();
        for (role, (repository, revision, _)) in &old.roles {
            let Some((_, pinned, pins)) = new.roles.get(role) else {
                continue;
            };
            let paths: BTreeSet<&str> = pins
                .iter()
                .filter_map(|pin| Some(pin.split_once("  ")?.1))
                .collect();
            moved.extend(files.iter().copied().filter(|(again, at, pin)| {
                *again == repository
                    && (!pinned.is_empty() && pinned != revision
                        || *at == revision
                            && !pins.contains(pin)
                            && pin
                                .split_once("  ")
                                .is_some_and(|(_, path)| paths.contains(path)))
            }));
        }
        freed.extend(files.iter().filter(|file| !moved.contains(file)).map(
            |(repository, revision, pin)| {
                format!("{}\n{repository}\n{pin}\n{revision}", old.source)
            },
        ));
    }
    // Those of models the download doesn't delete this time, which Lemonade keeps.
    let used: BTreeSet<String> = before
        .iter()
        .filter(|(name, old)| {
            now.get(*name).is_none_or(|new| {
                old.served || old.recipe_and_checkpoints == new.recipe_and_checkpoints
            })
        })
        .flat_map(|(_, registration)| registration.files())
        .collect();
    &freed - &used
}

/// Bytes models' files take: exactly, or `at_most` that, for the reason it gives, as when a model
/// shares some of its files with another but not all, as two quantizations share a projector,
/// since the catalog sizes models, not files, so `bytes` counts those shared files twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Taken {
    pub bytes: u64,
    pub at_most: Option<&'static str>,
}

/// The bytes of `now`'s files, from `files`, that `other`'s don't hold, each model sized by
/// `sizes`, or `other`'s by `other_sizes`. Without each file's size, a model whose files are partly
/// held adds its size less that of the largest model whose files are all its own, as a model's
/// variant with one more file shares the others; else its whole size.
pub fn adding(
    now: &BTreeMap<String, BTreeSet<String>>,
    sizes: &[Declared],
    other: &BTreeMap<String, BTreeSet<String>>,
    other_sizes: &[Declared],
) -> Taken {
    let size = |name: &String, sizes: &[Declared]| sizes.iter().find(|m| &m.name == name)?.mib;
    let mut counted: Vec<(&BTreeSet<String>, u64)> = other
        .iter()
        .map(|(name, files)| (files, size(name, other_sizes).unwrap_or_default()))
        .collect();
    let mut held: BTreeSet<&String> = other.values().flatten().collect();
    let mut models: Vec<(&BTreeSet<String>, u64)> = now
        .iter()
        .filter_map(|(name, files)| Some((files, size(name, sizes)?)))
        .collect();
    // The largest first, so a variant counts once, whole, and its base adds nothing.
    models.sort_by_key(|(_, mib)| std::cmp::Reverse(*mib));
    let mut added = 0;
    let mut at_most = None;
    for (files, mib) in models {
        if !files.iter().all(|file| held.contains(file)) {
            let shared = counted
                .iter()
                .filter(|(others, _)| !others.is_empty() && others.is_subset(files))
                .max_by_key(|(_, mib)| *mib);
            if !files
                .iter()
                .filter(|file| held.contains(file))
                .all(|file| shared.is_some_and(|(others, _)| others.contains(file)))
            {
                at_most = Some(TWICE);
            }
            added += mib.saturating_sub(shared.map_or(0, |(_, mib)| *mib));
            held.extend(files);
        }
        counted.push((files, mib));
    }
    // Lemonade resolves auto, a source naming no registry, only once it runs.
    let keys = |auto: bool| -> BTreeSet<&str> {
        now.values()
            .chain(other.values())
            .flatten()
            .filter_map(|file| {
                let (source, rest) = file.split_once('\n')?;
                ((source == "auto") == auto).then_some(rest)
            })
            .collect()
    };
    if !keys(true).is_disjoint(&keys(false)) {
        at_most = at_most.or(Some(AUTO));
    }
    Taken {
        bytes: added << 20,
        at_most,
    }
}

/// What an upgrade to `manifests`, Helm's rendered objects, of the models `declared`, adds to the
/// volume, and what the volume keeps meanwhile of the files of `deployed`, the last deployed
/// revision's objects, rendered with `values`, whose models `catalog`, that revision's chart's,
/// sizes, less those `freed` says the download deletes first: each side by its own sizes, as a
/// replaced model's may differ under its name.
pub fn adding_and_kept(
    manifests: &[Value],
    declared: &[Declared],
    deployed: &[Value],
    values: &Value,
    catalog: &models::Catalog,
) -> (Taken, Taken) {
    let freed = freed(&registrations(deployed), &registrations(manifests));
    let (now, before) = (files(manifests), files(deployed));
    let kept = self::declared(values, catalog);
    // Under auto, one run may fetch a model that names no source from the other registry than
    // another run did, so its files on one side vouch for none on the other.
    let named =
        |models: &BTreeMap<String, BTreeSet<String>>| -> BTreeMap<String, BTreeSet<String>> {
            models
                .iter()
                .map(|(name, files)| {
                    let named = files.iter().filter(|file| !file.starts_with("auto\n"));
                    (name.clone(), named.cloned().collect())
                })
                .collect()
        };
    let added = adding(&now, declared, &named(&before), &kept);
    // A model the download deletes some of the files of, but not all, keeps the rest at a size
    // l8s can't tell.
    let partly = before
        .values()
        .any(|files| !files.is_disjoint(&freed) && !files.is_subset(&freed));
    let left: BTreeMap<String, BTreeSet<String>> = before
        .into_iter()
        .map(|(name, files)| (name, &files - &freed))
        .collect();
    let remains = adding(&left, &kept, &named(&now), declared);
    // Where either side's source is auto, the same file of each may be one copy, from one registry.
    let keyed = |file: &String| {
        file.split_once('\n')
            .map(|(source, rest)| (source == "auto", rest.to_owned()))
    };
    let shared = left
        .values()
        .flatten()
        .filter_map(keyed)
        .any(|(auto, rest)| {
            now.values()
                .flatten()
                .filter_map(keyed)
                .any(|(theirs, again)| (auto || theirs) && rest == again)
        });
    (
        Taken {
            at_most: added.at_most.or(Some(HELD)),
            ..added
        },
        Taken {
            at_most: remains
                .at_most
                .or(partly.then_some(FREED))
                .or(shared.then_some(AUTO)),
            ..remains
        },
    )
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
        let catalog = models::catalog(settings)?;
        let declared = declared(&values, &catalog);
        let total = adding(&files(&manifests), &declared, &BTreeMap::new(), &[]);
        eprintln!("l8s: {}", fetch_line(&declared, total));
        self.check_disk(
            client.clone(),
            settings,
            &manifests,
            &declared,
            &catalog,
            total,
        )
        .await?;
        let nodes = Api::<Node>::all(client)
            .list(&ListParams::default())
            .await
            .map(|listed| listed.items)
            .map_err(|e| e.to_string());
        for line in memory_verdict(
            &lemonade_requests(&manifests),
            nodes.as_deref().map_err(Clone::clone),
        )? {
            eprintln!("l8s: {line}");
        }
        Ok(())
    }

    /// Refuses `declared`, the models, whose files take `total`, past the models' volume, the one
    /// there or the one in `manifests`, where its storage class holds it to its size, or a new
    /// volume's past the free disk under `disk`; for a volume in use, it notes at most the files
    /// the upgrade adds to the release's last deployed revision's, whose models `catalog` sizes.
    async fn check_disk(
        &self,
        client: Client,
        settings: &Settings,
        manifests: &[Value],
        declared: &[Declared],
        catalog: &models::Catalog,
        total: Taken,
    ) -> Result<(), String> {
        let claims: Api<PersistentVolumeClaim> =
            Api::namespaced(client.clone(), &settings.namespace);
        let existing = claims
            .get_opt(&format!("{}-models", settings.release))
            .await
            .map_err(|e| format!("reading the models' volume: {e}"))?;
        let rendered = manifests.iter().find(|m| {
            m.get("kind").and_then(Value::as_str) == Some("PersistentVolumeClaim")
                && m.pointer("/metadata/name").and_then(Value::as_str)
                    == Some(&format!("{}-models", settings.release))
        });
        let volume = existing
            .as_ref()
            .and_then(|c| c.status.as_ref()?.capacity.as_ref()?.get("storage"))
            .and_then(|q| bytes(&q.0))
            .or_else(|| volume_request(manifests, &settings.release));
        let class = existing
            .as_ref()
            .and_then(|c| c.spec.as_ref()?.storage_class_name.clone())
            .or_else(|| {
                rendered?
                    .pointer("/spec/storageClassName")?
                    .as_str()
                    .map(str::to_owned)
            });
        let provisioner = provisioner(client, class.as_deref()).await;
        // What the upgrade adds to the volume, and what the volume keeps of the last deployed
        // revision's meanwhile, its files this upgrade doesn't declare, where l8s can read them.
        let (adding, kept) = if existing.is_none() {
            (
                Some(total),
                Taken {
                    bytes: 0,
                    at_most: None,
                },
            )
        } else if let Some((deployed, values, sizes)) = deployed_release(settings)? {
            let sizes = catalog.with_models_of(&sizes)?;
            let (adding, kept) = adding_and_kept(manifests, declared, &deployed, &values, &sizes);
            (Some(adding), kept)
        } else {
            (
                None,
                Taken {
                    bytes: 0,
                    at_most: None,
                },
            )
        };
        if let Some(volume) = volume
            && let Some(note) = volume_verdict(total, kept, volume, provisioner.as_deref())?
        {
            eprintln!("l8s: {note}");
        }
        let Some(disk) = local_disk(self.disk.as_deref(), provisioner.as_deref()) else {
            eprintln!(
                "l8s: the cluster doesn't report the free disk under the models' volume, so l8s can't check it"
            );
            return Ok(());
        };
        eprintln!("l8s: {}", disk_verdict(disk, free_disk(disk)?, adding)?);
        Ok(())
    }
}

/// The rendered objects, values, and chart's catalog.yaml of the release's last revision Helm
/// deployed: `None` for a release Helm doesn't know, whose volume stays from before, or with no
/// deployed revision, as after a failed first install, whose download may have left any of its files.
fn deployed_release(settings: &Settings) -> Result<Option<(Vec<Value>, Value, String)>, String> {
    let history = match helm_output(settings, &["history", &settings.release, "-o", "json"]) {
        Ok(history) => history,
        Err(e) if e.contains("release: not found") => return Ok(None),
        Err(e) => return Err(e),
    };
    let history: Vec<Value> = serde_json::from_str(&history).map_err(|e| e.to_string())?;
    let Some(revision) = history
        .iter()
        .filter(|r| r.get("status").and_then(Value::as_str) == Some("deployed"))
        .filter_map(|r| r.get("revision").and_then(Value::as_u64))
        .max()
    else {
        return Ok(None);
    };
    let revision = revision.to_string();
    let release = helm_output(
        settings,
        &[
            "status",
            &settings.release,
            "--revision",
            &revision,
            "-o",
            "json",
        ],
    )?;
    // The chart's files hold its catalog; helm status leaves the chart out.
    let catalog = helm_output(
        settings,
        &[
            "get",
            "all",
            &settings.release,
            "--revision",
            &revision,
            "--template",
            r#"{{ range .Release.Chart.Files }}{{ if eq .Name "catalog.yaml" }}{{ printf "%s" .Data }}{{ end }}{{ end }}"#,
        ],
    )?;
    // helm status leaves out the chart's defaults, and config too where nothing was set.
    let values = helm_output(
        settings,
        &[
            "get",
            "values",
            &settings.release,
            "--all",
            "--revision",
            &revision,
            "-o",
            "json",
        ],
    )?;
    let values = serde_json::from_str(&values).map_err(|e| e.to_string())?;
    let (manifests, _) = rendered(release.as_bytes())?;
    Ok(Some((manifests, values, catalog)))
}

/// The provisioner of storage class `class`, or of the cluster's default class without one, where
/// l8s may read it.
async fn provisioner(client: Client, class: Option<&str>) -> Option<String> {
    let classes: Api<StorageClass> = Api::all(client);
    let class = match class.filter(|c| !c.is_empty()) {
        Some(class) => classes.get(class).await.ok()?,
        None => classes
            .list(&ListParams::default())
            .await
            .ok()?
            .items
            .into_iter()
            .find(|c| {
                c.metadata
                    .annotations
                    .as_ref()
                    .and_then(|a| a.get("storageclass.kubernetes.io/is-default-class"))
                    .is_some_and(|v| v == "true")
            })?,
    };
    Some(class.provisioner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Dirs, File, Flags};
    use crate::test_support::FORK;
    use std::fs;
    use std::process::Stdio;

    fn chart() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes")
    }

    fn catalog() -> models::Catalog {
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
        models::catalog(&settings).unwrap()
    }

    #[test]
    fn the_download_names_each_model_its_size_and_the_total() {
        let catalog = catalog();
        let values = serde_json::json!({"models": [
            "Whisper-Tiny",
            "Qwen3-1.7B-GGUF",
            {"name": "Mine-GGUF", "recipe": "llamacpp", "weightsMiB": 365},
            "Not-In-The-Catalog"
        ]});
        assert_eq!(
            fetch_line(
                &declared(&values, &catalog),
                Taken {
                    bytes: (75 + 1008 + 365) << 20,
                    at_most: Some(TWICE)
                }
            ),
            "the download fetches the files of Whisper-Tiny 75.0 MiB; Qwen3-1.7B-GGUF 1008.0 MiB; Mine-GGUF 365.0 MiB; Not-In-The-Catalog, its size unknown, up to 1.4 GiB in all, less any the models' volume holds already"
        );
        assert_eq!(
            fetch_line(
                &[],
                Taken {
                    bytes: 0,
                    at_most: None
                }
            ),
            "the release declares no models, so the download fetches none"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_download_s_total_counts_files_models_share_once() {
        let catalog = catalog();
        // The catalog's Qwen3-0.6B-GGUF, under a name of its own, as the download tests' -Again.
        let again = serde_json::json!({"name": "Qwen3-0.6B-Again", "recipe": "llamacpp", "weightsMiB": 365,
            "kvCacheKiBPerToken": 112, "computeKiBPerToken": 57, "kvCacheMiBPerSlot": 1,
            "checkpoints": {"main": {"checkpoint": "unsloth/Qwen3-0.6B-GGUF:Q4_0", "files": {
                "Qwen3-0.6B-Q4_0.gguf": "33bcc57074ec7b6eada5a90651ee546ec0c2b271002c22baf9f1b2dd1e8f75cb"}}}});
        let values = serde_json::json!({"models": ["Qwen3-0.6B-GGUF", again]});
        let set = format!("models={}", values["models"]);
        let manifests = rendered(&chart(), &["--set-json", &set]);
        let declared = declared(&values, &catalog);
        let total = adding(&files(&manifests), &declared, &BTreeMap::new(), &[]);
        assert_eq!(
            fetch_line(&declared, total),
            "the download fetches the files of Qwen3-0.6B-GGUF 365.0 MiB; Qwen3-0.6B-Again 365.0 MiB, 365.0 MiB in all, less any the models' volume holds already"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_same_files_from_another_source_count_apart() {
        let catalog = catalog();
        // The catalog's Qwen3-0.6B-GGUF, under a name of its own, from `source`, if any.
        let again = |source: Option<&str>| {
            let mut again = serde_json::json!({"name": "Qwen3-0.6B-Again", "recipe": "llamacpp",
                "weightsMiB": 365, "kvCacheKiBPerToken": 112, "computeKiBPerToken": 57, "kvCacheMiBPerSlot": 1,
                "checkpoints": {"main": {"checkpoint": "unsloth/Qwen3-0.6B-GGUF:Q4_0", "files": {
                    "Qwen3-0.6B-Q4_0.gguf": "33bcc57074ec7b6eada5a90651ee546ec0c2b271002c22baf9f1b2dd1e8f75cb"}}}});
            if let Some(source) = source {
                again["source"] = serde_json::json!(source);
            }
            again
        };
        let total = |again: Value, settings: &str| {
            let values = serde_json::json!({"models": ["Qwen3-0.6B-GGUF", again]});
            let set = format!("models={}", values["models"]);
            let manifests = rendered(&chart(), &["--set-json", &set, "--set-json", settings]);
            adding(
                &files(&manifests),
                &declared(&values, &catalog),
                &BTreeMap::new(),
                &[],
            )
            .bytes
                >> 20
        };
        // Lemonade keeps each source's files in a cache directory of its own,
        assert_eq!(total(again(Some("modelscope")), "settings={}"), 730);
        // and takes a model that names none from default_model_source.
        let modelscope = r#"settings={"default_model_source": "ms"}"#;
        assert_eq!(total(again(Some("huggingface")), modelscope), 730);
        // Its names for one source are one source.
        assert_eq!(total(again(Some("HF")), "settings={}"), 365);
        assert_eq!(total(again(Some("modelscope")), modelscope), 365);
    }

    #[cfg(unix)]
    #[test]
    fn under_an_auto_default_source_a_model_naming_none_counts_at_most() {
        let catalog = catalog();
        let auto = r#"settings={"default_model_source": "auto"}"#;
        // The catalog's Qwen3-0.6B-GGUF, under a name of its own, from Hugging Face.
        let again = serde_json::json!({"name": "Qwen3-0.6B-Again", "recipe": "llamacpp", "source": "huggingface",
            "weightsMiB": 365, "kvCacheKiBPerToken": 112, "computeKiBPerToken": 57, "kvCacheMiBPerSlot": 1,
            "checkpoints": {"main": {"checkpoint": "unsloth/Qwen3-0.6B-GGUF:Q4_0", "files": {
                "Qwen3-0.6B-Q4_0.gguf": "33bcc57074ec7b6eada5a90651ee546ec0c2b271002c22baf9f1b2dd1e8f75cb"}}}});
        let release = |models: Value, settings: &str| {
            let values = serde_json::json!({ "models": models });
            let set = format!("models={}", values["models"]);
            (
                rendered(&chart(), &["--set-json", &set, "--set-json", settings]),
                values,
            )
        };
        let total = |(manifests, values): &(Vec<Value>, Value)| {
            adding(
                &files(manifests),
                &declared(values, &catalog),
                &BTreeMap::new(),
                &[],
            )
        };
        // Lemonade fetches Qwen3-0.6B-GGUF from Hugging Face, sharing Again's file, or from
        // ModelScope, as it decides once it runs.
        assert_eq!(
            total(&release(
                serde_json::json!(["Qwen3-0.6B-GGUF", again]),
                auto
            )),
            Taken {
                bytes: 730 << 20,
                at_most: Some(AUTO)
            }
        );
        // Models that name no source take one registry in a run.
        assert_eq!(
            total(&release(serde_json::json!(["Qwen3-0.6B-GGUF"]), auto)),
            Taken {
                bytes: 365 << 20,
                at_most: None
            }
        );
        // The last revision's run may have fetched it from the other registry, so it counts.
        let added = |settings: &str| {
            let (deployed, before) = release(serde_json::json!(["Qwen3-0.6B-GGUF"]), settings);
            let (now, values) = release(serde_json::json!(["Qwen3-0.6B-GGUF"]), settings);
            adding_and_kept(
                &now,
                &declared(&values, &catalog),
                &deployed,
                &before,
                &catalog,
            )
            .0
        };
        assert_eq!(added(auto).bytes, 365 << 20);
        assert_eq!(added("settings={}").bytes, 0);
        // Qwen3-0.6B-GGUF dropped, and kept for one more upgrade, for a model of another name
        // with its files: the run may fetch those from the other registry, so a 500 MiB volume
        // may hold both copies.
        let mut renamed = again.clone();
        renamed.as_object_mut().unwrap().remove("source");
        let (deployed, before) = release(serde_json::json!(["Qwen3-0.6B-GGUF"]), auto);
        let now = release(serde_json::json!([renamed]), auto);
        let (_, kept) = adding_and_kept(
            &now.0,
            &declared(&now.1, &catalog),
            &deployed,
            &before,
            &catalog,
        );
        assert_eq!(
            volume_verdict(
                total(&now),
                kept,
                500.0 * 1024f64.powi(2),
                Some("ebs.csi.aws.com")
            ),
            Ok(Some(format!(
                "the models take up to 365.0 MiB, and the volume keeps 365.0 MiB of the last deployed revision's files while the download runs, more than the models' volume, 500.0 MiB, which ebs.csi.aws.com holds it to; {AUTO}, so l8s doesn't refuse them. If the download runs out of room: upgrade first without the models this replaces, so the next upgrade deletes their files before it downloads, or give the volume more"
            )))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_kept_hugging_face_model_may_share_its_files_with_an_auto_one() {
        let catalog = catalog();
        // The catalog's Qwen3-0.6B-GGUF, under a name of its own, from `source`, if any.
        let model = |name: &str, source: Option<&str>| {
            let mut model = serde_json::json!({"name": name, "recipe": "llamacpp", "weightsMiB": 365,
                "kvCacheKiBPerToken": 112, "computeKiBPerToken": 57, "kvCacheMiBPerSlot": 1,
                "checkpoints": {"main": {"checkpoint": "unsloth/Qwen3-0.6B-GGUF:Q4_0", "files": {
                    "Qwen3-0.6B-Q4_0.gguf": "33bcc57074ec7b6eada5a90651ee546ec0c2b271002c22baf9f1b2dd1e8f75cb"}}}});
            if let Some(source) = source {
                model["source"] = serde_json::json!(source);
            }
            model
        };
        let release = |model: Value| {
            let values = serde_json::json!({ "models": [model] });
            let set = format!("models={}", values["models"]);
            let auto = r#"settings={"default_model_source": "auto"}"#;
            (
                rendered(&chart(), &["--set-json", &set, "--set-json", auto]),
                values,
            )
        };
        // The download keeps the dropped Hugging Face model for one more upgrade, and Lemonade may
        // take the new one's files from Hugging Face too, one copy for both.
        let (deployed, before) = release(model("Mine-HF", Some("huggingface")));
        let (now, values) = release(model("Mine-Auto", None));
        let declared = declared(&values, &catalog);
        let (_, kept) = adding_and_kept(&now, &declared, &deployed, &before, &catalog);
        let total = adding(&files(&now), &declared, &BTreeMap::new(), &[]);
        assert_eq!(kept.at_most, Some(AUTO));
        assert!(
            volume_verdict(
                total,
                kept,
                500.0 * 1024f64.powi(2),
                Some("ebs.csi.aws.com")
            )
            .is_ok()
        );
    }

    /// `chart`'s objects as Helm renders them for a CPU install of a catalog model, with `set`.
    #[cfg(unix)]
    fn rendered(chart: &Path, set: &[&str]) -> Vec<Value> {
        let child = {
            let _fork = FORK.lock().unwrap();
            Command::new("helm")
                .args(["template", "lemonade"])
                .arg(chart)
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
                    "slimImage=l8s-lemonade:test",
                    "--set",
                    "node=host-1",
                ])
                .args(set)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        };
        let output = child.wait_with_output().unwrap();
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
        let manifests = rendered(&chart(), &[]);
        let requests = lemonade_requests(&manifests);
        let [(name, requested, _)] = requests.as_slice() else {
            panic!("{requests:?}")
        };
        assert_eq!(name, "lemonade");
        // What control resizes Lemonade's container to for the model's engine, from its ConfigMap,
        // and its pod's other container's 32 MiB: not the 512 MiB Lemonade starts at.
        assert_eq!(*requested, (7698.0 + 32.0) * 1024.0 * 1024.0);
        assert_eq!(
            volume_request(&manifests, "lemonade"),
            Some(100.0 * 1024f64.powi(3))
        );
        assert_eq!(volume_request(&manifests, "other"), None);
        let set = rendered(
            &chart(),
            &[
                "--set",
                "resources.requests.memory=3Gi",
                "--set",
                "storage.size=20Gi",
            ],
        );
        let sized = |manifests: &[Value]| {
            lemonade_requests(manifests)
                .into_iter()
                .map(|(name, requested, _)| (name, requested))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            sized(&set),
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
        // A memory limit alone, which Kubernetes takes as the request too.
        let limited = rendered(&chart(), &["--set", "resources.limits.memory=4Gi"]);
        assert_eq!(
            sized(&limited),
            vec![(
                "lemonade".to_owned(),
                4.0 * 1024f64.powi(3) + 32.0 * 1024f64.powi(2)
            )]
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_docs_say_what_lemonade_asks_for_on_an_l8s_install_on_the_cpu() {
        const MIB: f64 = 1024.0 * 1024.0;
        let playbook = include_str!("../../../../docs/playbooks/lemonade-on-kubernetes.md");
        let quickstart = include_str!("../../../../docs/playbooks/quickstart.md");
        let parallel = format!(
            "engineParallel={}",
            crate::cmd::install::CPU_ENGINE_PARALLEL
        );
        // Each counts the whole install, Lemonade's pod and the gateway's, or Lemonade's container
        // alone, which control resizes.
        for (doc, section, before, after, whole) in [
            (
                quickstart,
                None,
                "and the install asks it for ",
                " MiB.",
                true,
            ),
            (
                playbook,
                Some("## Give each person a key"),
                "Lemonade's pod asks Kubernetes for ",
                " MiB of memory for the two",
                false,
            ),
        ] {
            let doc = doc.replace('\r', "");
            let (_, said) = doc.split_once(before).unwrap();
            let (said, _) = said.split_once(after).unwrap();
            let said: f64 = said.replace(',', "").parse().unwrap();
            let mut set = vec!["--set", &parallel];
            let engines = section.map(|section| {
                let (_, block) = doc.split_once(section).unwrap();
                let (head, block) = block.split_once("```yaml\n").unwrap();
                let indent = head.len() - head.trim_end_matches(' ').len();
                let (block, _) = block.split_once("```").unwrap();
                let block = block
                    .lines()
                    .map(|line| line.get(indent..).unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join("\n");
                let values: Value = serde_saphyr::from_str(&block).unwrap();
                format!("engines={}", values["engines"])
            });
            if let Some(engines) = &engines {
                set.extend(["--set-json", engines]);
            }
            let manifests = rendered(&chart(), &set);
            let gateway: f64 = manifests
                .iter()
                .filter(|m| {
                    m.get("kind").and_then(Value::as_str) == Some("Deployment")
                        && m.pointer("/metadata/labels/app.kubernetes.io~1component")
                            .and_then(Value::as_str)
                            == Some("gateway")
                })
                .flat_map(|m| {
                    m.pointer("/spec/template/spec/containers")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                })
                .filter_map(|c| bytes(c.pointer("/resources/requests/memory")?.as_str()?))
                .sum();
            assert!(gateway > 0.0);
            // Lemonade's pod's other container asks for 32 MiB.
            let lemonade = if whole {
                said * MIB - gateway
            } else {
                (said + 32.0) * MIB
            };
            assert_eq!(
                lemonade_requests(&manifests)
                    .into_iter()
                    .map(|(name, requested, _)| (name, requested))
                    .collect::<Vec<_>>(),
                vec![("lemonade".to_owned(), lemonade)],
                "{before}{said}{after}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_quantity_given_as_a_number_of_bytes_counts_too() {
        // Helm renders a number unquoted, as the chart's schema lets a memory request be.
        let bytes = rendered(
            &chart(),
            &[
                "--set-json",
                r#"resources={"requests": {"memory": 8589934592}}"#,
            ],
        );
        let requests = lemonade_requests(&bytes);
        let [(name, requested, pod)] = requests.as_slice() else {
            panic!("{requests:?}")
        };
        assert_eq!(name, "lemonade");
        assert_eq!(*requested, 8.0 * 1024f64.powi(3) + 32.0 * 1024f64.powi(2));
        // Still pinned where the chart pins it.
        assert!(pod.affinity.is_some(), "{pod:?}");
        // A volume's size in bytes, a string in values, which the PVC's template renders unquoted.
        let sized = rendered(
            &chart(),
            &["--set-json", r#"storage={"size": "1073741824"}"#],
        );
        assert_eq!(volume_request(&sized, "lemonade"), Some(1024f64.powi(3)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn df_says_the_free_disk_under_the_nearest_directory_that_exists() {
        let (below, here) = {
            let _fork = FORK.lock().unwrap();
            (
                free_disk(Path::new("/tmp/l8s-no-such-directory/below")).unwrap(),
                free_disk(Path::new("/tmp")).unwrap(),
            )
        };
        // The same disk, read twice, while other processes write to it.
        assert!(below.abs_diff(here) < 256 << 20, "{below} {here}");
        assert!(here > 0);
    }

    fn node(name: &str, kernel: &str, allocatable: &str) -> Node {
        serde_json::from_value(serde_json::json!({
            "metadata": {"name": name, "labels": {"kubernetes.io/arch": "amd64"}},
            "status": {
                "allocatable": {"memory": allocatable},
                "nodeInfo": {
                    "kernelVersion": kernel, "architecture": "amd64", "bootID": "", "containerRuntimeVersion": "",
                    "kubeProxyVersion": "", "kubeletVersion": "", "machineID": "", "operatingSystem": "linux",
                    "osImage": "", "systemUUID": ""
                }
            }
        }))
        .unwrap()
    }

    #[test]
    fn a_volume_refuses_models_past_its_size_only_where_its_storage_holds_it_to_that() {
        let gib = |n: u64| Taken {
            bytes: n << 30,
            at_most: None,
        };
        let none = gib(0);
        let volume = 100.0 * 1024f64.powi(3);
        assert_eq!(
            volume_verdict(gib(100), none, volume, Some("ebs.csi.aws.com")),
            Ok(None)
        );
        assert_eq!(
            volume_verdict(gib(135), none, volume, Some("ebs.csi.aws.com")),
            Err("the models take 135.0 GiB, more than the models' volume, 100.0 GiB, which ebs.csi.aws.com holds it to: declare fewer models, or give the volume more, where its storage class lets it grow".to_owned())
        );
        // K3s's local-path, l8s install's, and the like keep files past a volume's size.
        for p in [
            "rancher.io/local-path",
            "microk8s.io/hostpath",
            "openebs.io/local",
            "docker.io/hostpath",
        ] {
            assert_eq!(
                volume_verdict(gib(135), none, volume, Some(p)),
                Ok(Some(format!(
                    "the models take 135.0 GiB, more than the models' volume asks for, 100.0 GiB; {p} isn't one l8s knows holds a volume to its size, as local-path and hostPath storage don't, so the disk under it decides"
                )))
            );
        }
        assert!(
            volume_verdict(gib(135), none, volume, None)
                .unwrap()
                .unwrap()
                .ends_with("l8s can't read whether its storage class holds it to that")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_model_s_files_count_against_the_volume_while_the_download_runs() {
        let catalog = catalog();
        let release = |entries: Value| {
            let set = format!("models={entries}");
            let values = serde_json::json!({ "models": entries });
            (rendered(&chart(), &["--set-json", &set]), values)
        };
        let replaced = |(manifests, values): &(Vec<Value>, Value),
                        (deployed, before): &(Vec<Value>, Value)| {
            let (added, kept) = adding_and_kept(
                manifests,
                &declared(values, &catalog),
                deployed,
                before,
                &catalog,
            );
            assert_eq!((added.at_most, kept.at_most), (Some(HELD), None));
            (added, kept)
        };
        let before = release(serde_json::json!(["Qwen3-4B-Instruct-2507-GGUF"]));
        let now = release(serde_json::json!(["Qwen3-0.6B-GGUF"]));
        let (added, kept) = replaced(&now, &before);
        assert_eq!((added.bytes, kept.bytes), (365 << 20, 2382 << 20));
        // A model replaced under its name, larger now: each side counts at its own size, and its
        // gateway engine keeps the old file while the new one downloads.
        let mine = |file: &str, mib: u64| {
            serde_json::json!([{"name": "Mine-GGUF", "recipe": "llamacpp", "weightsMiB": mib,
                "kvCacheKiBPerToken": 112, "computeKiBPerToken": 57, "kvCacheMiBPerSlot": 0,
                "checkpoints": {"main": {"checkpoint": format!("org/mine-GGUF:{file}"),
                    "files": {file: "c".repeat(64)}}}}])
        };
        let grown = replaced(
            &release(mine("mine-Q8_0.gguf", 4096)),
            &release(mine("mine-Q4_0.gguf", 1024)),
        );
        assert_eq!((grown.0.bytes, grown.1.bytes), (4096 << 20, 1024 << 20));
        // What the volume check weighs: all the upgrade's files, as against an empty volume.
        let total = adding(
            &files(&now.0),
            &declared(&now.1, &catalog),
            &BTreeMap::new(),
            &[],
        );
        let volume = 2.5 * 1024f64.powi(3);
        assert_eq!(
            volume_verdict(total, kept, volume, Some("ebs.csi.aws.com")),
            Err("the models take 365.0 MiB, and the volume keeps 2.3 GiB of the last deployed revision's files while the download runs, more than the models' volume, 2.5 GiB, which ebs.csi.aws.com holds it to: upgrade first without the models this replaces, so the next upgrade deletes their files before it downloads, or give the volume more, where its storage class lets it grow".to_owned())
        );
        // Once an upgrade without the replaced model is the last deployed, the volume holds it.
        let (_, nothing_kept) = replaced(&now, &(Vec::new(), Value::Null));
        assert_eq!(
            volume_verdict(total, nothing_kept, volume, Some("ebs.csi.aws.com")),
            Ok(None)
        );
    }

    /// Mine-GGUF, 9 GiB, rendered with the gateway or not, and its values: each role's
    /// checkpoint, `repository:variant`, with its one file pinned to `sha` at `revision`.
    #[cfg(unix)]
    fn mine(
        roles: &[(&str, &str, &str, char)],
        revision: &str,
        gateway: bool,
    ) -> (Vec<Value>, Value) {
        let checkpoints: serde_json::Map<String, Value> = roles
            .iter()
            .map(|(role, checkpoint, file, sha)| {
                let pinned = serde_json::json!({"checkpoint": checkpoint, "revision": revision,
                    "files": {*file: sha.to_string().repeat(64)}});
                ((*role).to_owned(), pinned)
            })
            .collect();
        let entries = serde_json::json!([{"name": "Mine-GGUF", "recipe": "llamacpp",
            "weightsMiB": 9216, "kvCacheKiBPerToken": 112, "computeKiBPerToken": 57,
            "kvCacheMiBPerSlot": 0, "checkpoints": checkpoints}]);
        let (set, gateway) = (
            format!("models={entries}"),
            format!("gateway.enabled={gateway}"),
        );
        (
            rendered(&chart(), &["--set-json", &set, "--set", &gateway]),
            serde_json::json!({ "models": entries }),
        )
    }

    /// What the volume keeps of `deployed`'s files while the download upgrades it to `now`.
    #[cfg(unix)]
    fn kept(
        (deployed, before): &(Vec<Value>, Value),
        (now, values): &(Vec<Value>, Value),
    ) -> Taken {
        let catalog = catalog();
        adding_and_kept(now, &declared(values, &catalog), deployed, before, &catalog).1
    }

    const Q4: &str = "org/mine-GGUF:mine-Q4_0.gguf";
    const Q8: &str = "org/mine-GGUF:mine-Q8_0.gguf";

    #[cfg(unix)]
    #[test]
    fn a_replaced_model_s_file_is_deleted_before_its_replacement_downloads_unless_an_engine_uses_it()
     {
        let a = "a".repeat(40);
        let (q4, q8) = (
            [("main", Q4, "mine-Q4_0.gguf", 'c')],
            [("main", Q8, "mine-Q8_0.gguf", 'c')],
        );
        let total = Taken {
            bytes: 9 << 30,
            at_most: None,
        };
        let volume = 10.0 * 1024f64.powi(3);
        // Without the gateway, Lemonade's delete removes the old file, which nothing else uses,
        // before the download imports the new one, so 9 GiB for 9 GiB fits a 10 GiB volume.
        let deleted = kept(&mine(&q4, &a, false), &mine(&q8, &a, false));
        assert_eq!(deleted.bytes, 0);
        assert_eq!(
            volume_verdict(total, deleted, volume, Some("ebs.csi.aws.com")),
            Ok(None)
        );
        // The gateway's engine registers the same file under a name of its own, so Lemonade keeps it.
        let served = kept(&mine(&q4, &a, true), &mine(&q8, &a, true));
        assert_eq!(served.bytes, 9 << 30);
        // With hostKinds, the download's ConfigMap lists no engines, though a host's does: the
        // download's Lemonade, which deletes, registers none, here as Helm would render it.
        let hosts = |(mut manifests, values): (Vec<Value>, Value)| {
            for data in manifests
                .iter_mut()
                .filter_map(|m| m.get_mut("data")?.as_object_mut())
                .filter(|data| data.contains_key("download.json"))
            {
                data.retain(|key, _| key != "engines.txt" && !key.starts_with("engine-"));
            }
            (manifests, values)
        };
        let downloaded = kept(&hosts(mine(&q4, &a, true)), &hosts(mine(&q8, &a, true)));
        assert_eq!(
            volume_verdict(total, downloaded, volume, Some("ebs.csi.aws.com")),
            Ok(None)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_model_whose_files_all_go_shares_none_with_another_the_volume_keeps() {
        let catalog = catalog();
        let a = "a".repeat(40);
        let release = |main: &str, qwen: bool| {
            let (mut manifests, mut values) = mine(&[("main", main, "mine.gguf", 'c')], &a, false);
            if qwen {
                values["models"]
                    .as_array_mut()
                    .unwrap()
                    .push(serde_json::json!("Qwen3-0.6B-GGUF"));
                let set = format!("models={}", values["models"]);
                manifests = rendered(
                    &chart(),
                    &["--set-json", &set, "--set", "gateway.enabled=false"],
                );
            }
            (manifests, values)
        };
        // Mine-GGUF's file goes before its replacement downloads, while Qwen3-0.6B-GGUF, which
        // the upgrade drops, stays for one more upgrade.
        let ((deployed, before), (now, values)) = (release(Q4, true), release(Q8, false));
        let (_, kept) = adding_and_kept(
            &now,
            &declared(&values, &catalog),
            &deployed,
            &before,
            &catalog,
        );
        assert_eq!(kept.bytes, 365 << 20);
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_model_s_file_the_download_moves_aside_stays_while_it_runs() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let q4 = [("main", Q4, "mine-Q4_0.gguf", 'c')];
        // So Lemonade's delete doesn't find it: where the role pins another revision, of this
        // repository or another,
        for other in [Q8, "org/other-GGUF:mine-Q8_0.gguf"] {
            let aside = kept(
                &mine(&q4, &a, false),
                &mine(&[("main", other, "mine-Q8_0.gguf", 'c')], &b, false),
            );
            assert_eq!(aside.bytes, 9 << 30, "{other}");
        }
        // or where it pins the same path to other contents, here under the variant's alias.
        let alias = [("main", "org/mine-GGUF:Q4_0", "mine-Q4_0.gguf", 'd')];
        assert_eq!(
            kept(&mine(&q4, &a, false), &mine(&alias, &a, false)).bytes,
            9 << 30
        );
        // A projector repinned in place stays, while the main file goes: what stays, l8s can't size.
        let projector = "org/mine-GGUF:mmproj.gguf";
        let partly = kept(
            &mine(
                &[q4[0], ("mmproj", projector, "mmproj.gguf", 'e')],
                &a,
                false,
            ),
            &mine(
                &[
                    ("main", Q8, "mine-Q8_0.gguf", 'c'),
                    ("mmproj", projector, "mmproj.gguf", 'f'),
                ],
                &a,
                false,
            ),
        );
        assert_eq!(partly.at_most, Some(FREED));
    }

    #[cfg(unix)]
    #[test]
    fn a_model_the_volume_may_still_hold_is_noted_not_refused_on_the_disk() {
        let catalog = catalog();
        let release = |entries: Value| {
            let set = format!("models={entries}");
            (
                rendered(&chart(), &["--set-json", &set]),
                serde_json::json!({ "models": entries }),
            )
        };
        // Qwen3-4B, removed by the last deployed revision, stays on the volume for one more
        // upgrade, as download.yaml deletes what's undeclared a revision late.
        let (deployed, before) = release(serde_json::json!(["Qwen3-0.6B-GGUF"]));
        let (manifests, values) = release(serde_json::json!([
            "Qwen3-0.6B-GGUF",
            "Qwen3-4B-Instruct-2507-GGUF"
        ]));
        let (added, _) = adding_and_kept(
            &manifests,
            &declared(&values, &catalog),
            &deployed,
            &before,
            &catalog,
        );
        assert_eq!(
            disk_verdict(Path::new(K3S_STORAGE), 1 << 30, Some(added)),
            Ok("the models this adds take up to 2.3 GiB, and the disk under /var/lib/rancher/k3s/storage has 1.0 GiB free; the volume may hold some of their files already, from an earlier revision or a failed download, so l8s doesn't refuse them".to_owned())
        );
    }

    #[test]
    fn the_disk_under_k3s_s_storage_counts_only_for_a_local_path_volume() {
        let disk = Path::new(K3S_STORAGE);
        assert_eq!(
            local_disk(Some(disk), Some("rancher.io/local-path")),
            Some(disk)
        );
        // storage.className can put the volume elsewhere, on the same K3s.
        assert_eq!(local_disk(Some(disk), Some("driver.longhorn.io")), None);
        assert_eq!(local_disk(Some(disk), Some("rbd.csi.ceph.com")), None);
        assert_eq!(local_disk(Some(disk), None), None);
        assert_eq!(local_disk(None, Some("rancher.io/local-path")), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_files_the_volume_keeps_are_sized_by_the_deployed_chart_s_catalog() {
        let catalog = catalog();
        // An older chart whose catalog pinned Qwen3-4B to other files, of another size.
        let dir = std::env::temp_dir().join(format!("l8s-fits-older-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let older = dir.join("lemonnetes");
        let copied = {
            let _fork = FORK.lock().unwrap();
            Command::new("cp")
                .arg("-R")
                .arg(chart())
                .arg(&older)
                .status()
                .unwrap()
        };
        assert!(copied.success());
        let text = fs::read_to_string(older.join("catalog.yaml")).unwrap();
        let text = text
            .replacen("weightsMiB: 2382", "weightsMiB: 9999", 1)
            .replacen(
                "3605803b982cb64aead44f6c1b2ae36e3acdb41d8e46c8a94c6533bc4c67e597",
                &"0".repeat(64),
                1,
            );
        fs::write(older.join("catalog.yaml"), &text).unwrap();
        let set = |name: &str| format!(r#"models=["{name}"]"#);
        let deployed = rendered(&older, &["--set-json", &set("Qwen3-4B-Instruct-2507-GGUF")]);
        let manifests = rendered(&chart(), &["--set-json", &set("Qwen3-0.6B-GGUF")]);
        fs::remove_dir_all(&dir).unwrap();
        let values = serde_json::json!({"models": ["Qwen3-4B-Instruct-2507-GGUF"]});
        let now = declared(
            &serde_json::json!({"models": ["Qwen3-0.6B-GGUF"]}),
            &catalog,
        );
        let (_, kept) = adding_and_kept(
            &manifests,
            &now,
            &deployed,
            &values,
            &catalog.with_models_of(&text).unwrap(),
        );
        assert_eq!(kept.bytes, 9999 << 20);
    }

    #[cfg(unix)]
    #[test]
    fn a_model_of_another_name_with_the_same_files_adds_nothing() {
        // The catalog's Qwen3-0.6B-GGUF, under a name of its own, as the download tests' -Again.
        let again = serde_json::json!({"name": "Qwen3-0.6B-Again", "recipe": "llamacpp", "weightsMiB": 365,
            "kvCacheKiBPerToken": 112, "computeKiBPerToken": 57, "kvCacheMiBPerSlot": 1,
            "checkpoints": {"main": {"checkpoint": "unsloth/Qwen3-0.6B-GGUF:Q4_0", "files": {
                "Qwen3-0.6B-Q4_0.gguf": "33bcc57074ec7b6eada5a90651ee546ec0c2b271002c22baf9f1b2dd1e8f75cb"}}}});
        let held = |entries: Value| {
            files(&rendered(
                &chart(),
                &["--set-json", &format!("models={entries}")],
            ))
        };
        let sizes = [
            Declared {
                name: "Qwen3-0.6B-GGUF".to_owned(),
                mib: Some(365),
            },
            Declared {
                name: "Qwen3-0.6B-Again".to_owned(),
                mib: Some(365),
            },
        ];
        let deployed = held(serde_json::json!(["Qwen3-0.6B-GGUF"]));
        let both = held(serde_json::json!(["Qwen3-0.6B-GGUF", again]));
        assert_eq!(
            adding(&both, &sizes, &deployed, &sizes),
            Taken {
                bytes: 0,
                at_most: None
            }
        );
        // Their files take the volume once.
        assert_eq!(
            adding(&both, &sizes, &BTreeMap::new(), &[]),
            Taken {
                bytes: 365 << 20,
                at_most: None
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_variant_that_shares_its_base_s_files_counts_only_its_own() {
        // As Gemma-4-26B-A4B-it-MTP-GGUF is Gemma-4-26B-A4B-it-GGUF's main and mmproj, and a draft.
        let checkpoint = |file: &str, sha: char| serde_json::json!({"checkpoint": format!("org/m-GGUF:{file}"), "files": {file: sha.to_string().repeat(64)}});
        let model = |name: &str, mib: u64, draft: bool| {
            let mut checkpoints = serde_json::json!({"main": checkpoint("m.gguf", 'a'), "mmproj": checkpoint("mmproj.gguf", 'b')});
            if draft {
                checkpoints["draft"] = checkpoint("draft.gguf", 'c');
            }
            serde_json::json!({"name": name, "recipe": "llamacpp", "weightsMiB": mib,
                "kvCacheKiBPerToken": 112, "computeKiBPerToken": 57, "kvCacheMiBPerSlot": 1, "computeMiB": 10,
                "checkpoints": checkpoints})
        };
        let held = |entries: Value| {
            files(&rendered(
                &chart(),
                &["--set-json", &format!("models={entries}")],
            ))
        };
        let sizes = [
            Declared {
                name: "M-GGUF".to_owned(),
                mib: Some(1000),
            },
            Declared {
                name: "M-MTP-GGUF".to_owned(),
                mib: Some(1100),
            },
        ];
        let both = held(serde_json::json!([
            model("M-GGUF", 1000, false),
            model("M-MTP-GGUF", 1100, true)
        ]));
        assert_eq!(
            adding(&both, &sizes, &BTreeMap::new(), &[]),
            Taken {
                bytes: 1100 << 20,
                at_most: None
            }
        );
        // The variant on a volume that holds the base adds its draft alone.
        let base = held(serde_json::json!([model("M-GGUF", 1000, false)]));
        let variant = held(serde_json::json!([model("M-MTP-GGUF", 1100, true)]));
        assert_eq!(
            adding(&variant, &sizes, &base, &sizes),
            Taken {
                bytes: 100 << 20,
                at_most: None
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn models_that_share_some_files_but_not_all_are_noted_not_refused() {
        // Two quantizations of one model, sharing its projector, which l8s can't size apart.
        let checkpoint = |file: &str, sha: char| serde_json::json!({"checkpoint": format!("org/m-GGUF:{file}"), "files": {file: sha.to_string().repeat(64)}});
        let model = |name: &str, mib: u64, main: &str, sha: char| {
            serde_json::json!({"name": name, "recipe": "llamacpp", "weightsMiB": mib,
                "kvCacheKiBPerToken": 112, "computeKiBPerToken": 57, "kvCacheMiBPerSlot": 1, "computeMiB": 10,
                "checkpoints": {"main": checkpoint(main, sha), "mmproj": checkpoint("mmproj.gguf", 'b')}})
        };
        let both = serde_json::json!([
            model("M-Q4-GGUF", 1000, "m-Q4.gguf", 'a'),
            model("M-Q8-GGUF", 1200, "m-Q8.gguf", 'c')
        ]);
        let both = files(&rendered(
            &chart(),
            &["--set-json", &format!("models={both}")],
        ));
        let sizes = [
            Declared {
                name: "M-Q4-GGUF".to_owned(),
                mib: Some(1000),
            },
            Declared {
                name: "M-Q8-GGUF".to_owned(),
                mib: Some(1200),
            },
        ];
        let taken = adding(&both, &sizes, &BTreeMap::new(), &[]);
        assert_eq!(
            taken,
            Taken {
                bytes: 2200 << 20,
                at_most: Some(TWICE)
            }
        );
        let volume = 2150.0 * 1024f64.powi(2);
        assert_eq!(
            volume_verdict(taken, Taken { bytes: 0, at_most: None }, volume, Some("ebs.csi.aws.com")),
            Ok(Some("the models take up to 2.1 GiB, more than the models' volume, 2.1 GiB, which ebs.csi.aws.com holds it to; some of them share files that l8s can't size apart and counts twice, so l8s doesn't refuse them. If the download runs out of room: declare fewer models, or give the volume more".to_owned()))
        );
        assert_eq!(
            disk_verdict(Path::new(K3S_STORAGE), 2150 << 20, Some(taken)),
            Ok("the models this adds take up to 2.1 GiB, and the disk under /var/lib/rancher/k3s/storage has 2.1 GiB free; some of them share files that l8s can't size apart and counts twice, so l8s doesn't refuse them".to_owned())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_switch_to_a_variant_or_to_a_file_s_full_name_counts_only_what_s_new() {
        let catalog = catalog();
        // On a GPU, where the catalog serves Gemma-4-26B-A4B-it.
        let release = |entries: Value| {
            let set = format!("models={entries}");
            let gpu = [
                "--set",
                "backend=auto",
                "--set-json",
                r#"devices={"amd.com/gpu":1}"#,
            ];
            let gpu = gpu.into_iter().chain([
                "--set",
                "gpuMemoryMiB=64000",
                "--set-json",
                "deviceGroups=[992]",
            ]);
            let manifests = rendered(
                &chart(),
                &gpu.chain(["--set-json", set.as_str()]).collect::<Vec<_>>(),
            );
            let values = serde_json::json!({ "models": entries });
            (manifests, values)
        };
        let switched = |(now, values): &(Vec<Value>, Value),
                        (before, deployed): &(Vec<Value>, Value)| {
            let (added, kept) =
                adding_and_kept(now, &declared(values, &catalog), before, deployed, &catalog);
            assert_eq!((added.at_most, kept.at_most), (Some(HELD), None));
            (added.bytes >> 20, kept.bytes >> 20)
        };
        // Gemma-4-26B-A4B-it-GGUF to its MTP variant: the draft alone is new, and nothing goes.
        let base = release(serde_json::json!(["Gemma-4-26B-A4B-it-GGUF"]));
        let mtp = release(serde_json::json!(["Gemma-4-26B-A4B-it-MTP-GGUF"]));
        assert_eq!(switched(&mtp, &base), (17741 - 17301, 0));
        // A checkpoint's variant alias, then the same file by its full name.
        let qwen = |checkpoint: &str| {
            serde_json::json!([{"name": "Qwen3-0.6B", "recipe": "llamacpp", "weightsMiB": 365,
                "kvCacheKiBPerToken": 112, "computeKiBPerToken": 57, "kvCacheMiBPerSlot": 1,
                "checkpoints": {"main": {"checkpoint": checkpoint, "files": {
                    "Qwen3-0.6B-Q4_0.gguf": "33bcc57074ec7b6eada5a90651ee546ec0c2b271002c22baf9f1b2dd1e8f75cb"}}}}])
        };
        let alias = release(qwen("unsloth/Qwen3-0.6B-GGUF:Q4_0"));
        let full = release(qwen("unsloth/Qwen3-0.6B-GGUF:Qwen3-0.6B-Q4_0.gguf"));
        assert_eq!(switched(&full, &alias), (0, 0));
    }

    #[cfg(unix)]
    #[test]
    fn a_model_pinned_to_another_revision_downloads_again() {
        let pinned = |revision: String| {
            let entry = serde_json::json!([{"name": "Mine-GGUF", "recipe": "llamacpp", "weightsMiB": 365,
                "kvCacheKiBPerToken": 112, "computeKiBPerToken": 57, "kvCacheMiBPerSlot": 0,
                "checkpoints": {"main": {"checkpoint": "org/mine-GGUF:mine.gguf", "revision": revision,
                    "files": {"mine.gguf": "c".repeat(64)}}}}]);
            files(&rendered(
                &chart(),
                &["--set-json", &format!("models={entry}")],
            ))
        };
        let sizes = [Declared {
            name: "Mine-GGUF".to_owned(),
            mib: Some(365),
        }];
        let (old, new) = (pinned("a".repeat(40)), pinned("b".repeat(40)));
        assert_eq!(
            adding(&new, &sizes, &old, &sizes),
            Taken {
                bytes: 365 << 20,
                at_most: None
            }
        );
        assert_eq!(
            adding(&old, &sizes, &pinned("a".repeat(40)), &sizes),
            Taken {
                bytes: 0,
                at_most: None
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_upgrade_adds_the_files_its_models_resolve_to_that_the_deployed_revision_didnt() {
        let catalog = catalog();
        let mine = |file: &str, sampling: f64| {
            serde_json::json!({"name": "Mine-GGUF", "recipe": "llamacpp", "weightsMiB": 365,
                "kvCacheKiBPerToken": 112, "computeKiBPerToken": 57, "kvCacheMiBPerSlot": 0,
                "sampling": {"temperature": sampling},
                "checkpoints": {"main": {"checkpoint": format!("org/mine-GGUF:{file}"),
                    "files": {file: "c".repeat(64)}}}})
        };
        let held = |chart: &Path, entries: Value| {
            let set = format!("models={entries}");
            (
                files(&rendered(chart, &["--set-json", &set])),
                serde_json::json!({ "models": entries }),
            )
        };
        let added =
            |(now, values): &(BTreeMap<String, BTreeSet<String>>, Value),
             (deployed, before): &(BTreeMap<String, BTreeSet<String>>, Value)| {
                adding(
                    now,
                    &declared(values, &catalog),
                    deployed,
                    &declared(before, &catalog),
                )
                .bytes
                    >> 20
            };
        let entries = serde_json::json!([
            "Qwen3-4B-Instruct-2507-GGUF",
            "Whisper-Tiny",
            mine("mine-Q4_0.gguf", 0.7)
        ]);
        let deployed = held(&chart(), entries.clone());
        assert_eq!(deployed.0.len(), 3, "{:?}", deployed.0);

        // Another chart version that resolves every model to the same files adds none.
        let dir = std::env::temp_dir().join(format!("l8s-fits-charts-{}", std::process::id()));
        let copy = |name: &str, edit: &dyn Fn(&Path)| {
            let to = dir.join(name);
            fs::create_dir_all(&dir).unwrap();
            let copied = {
                let _fork = FORK.lock().unwrap();
                Command::new("cp")
                    .arg("-R")
                    .arg(chart())
                    .arg(&to)
                    .status()
                    .unwrap()
            };
            assert!(copied.success());
            edit(&to);
            to
        };
        let edited = |path: &Path, from: &str, to: &str| {
            let text = fs::read_to_string(path).unwrap();
            assert!(text.contains(from), "{}", path.display());
            fs::write(path, text.replacen(from, to, 1)).unwrap();
        };
        let bumped = copy("bumped", &|c| {
            edited(&c.join("Chart.yaml"), "\nversion: ", "\nversion: 9.9.9-");
        });
        assert_eq!(added(&held(&bumped, entries.clone()), &deployed), 0);
        // The same version with a catalog model's pin changed downloads that model again.
        let repinned = copy("repinned", &|c| {
            edited(
                &c.join("catalog.yaml"),
                "3605803b982cb64aead44f6c1b2ae36e3acdb41d8e46c8a94c6533bc4c67e597",
                "0000000000000000000000000000000000000000000000000000000000000000",
            );
        });
        let repinning = added(&held(&repinned, entries.clone()), &deployed);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(repinning, 2382);

        // A changed checkpoint in values, under the same name, downloads again; sampling doesn't.
        let changed = serde_json::json!([
            "Qwen3-4B-Instruct-2507-GGUF",
            "Whisper-Tiny",
            mine("mine-Q8_0.gguf", 0.7)
        ]);
        assert_eq!(added(&held(&chart(), changed), &deployed), 365);
        let resampled = serde_json::json!([
            "Qwen3-4B-Instruct-2507-GGUF",
            "Whisper-Tiny",
            mine("mine-Q4_0.gguf", 0.2)
        ]);
        assert_eq!(added(&held(&chart(), resampled), &deployed), 0);
        let more = serde_json::json!([
            "Qwen3-4B-Instruct-2507-GGUF",
            "Whisper-Tiny",
            mine("mine-Q4_0.gguf", 0.7),
            "Whisper-Base"
        ]);
        assert_eq!(added(&held(&chart(), more), &deployed), 142);
        // Against an empty volume, every model counts.
        let none = (BTreeMap::new(), Value::Null);
        assert_eq!(added(&held(&chart(), entries), &none), 2382 + 75 + 365);
    }

    #[test]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG, and Helm"]
    fn a_deployed_revision_gives_its_chart_s_catalog_and_one_never_deployed_leaves_the_volume_unknown()
     {
        let kubeconfig = std::env::var("L8S_KUBECONFIG")
            .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
        let dir = std::env::temp_dir().join(format!("l8s-fits-never-{}", std::process::id()));
        // A chart whose one object the API server refuses, so Helm records a failed install.
        fs::create_dir_all(dir.join("chart/templates")).unwrap();
        fs::write(
            dir.join("chart/Chart.yaml"),
            "apiVersion: v2\nname: never\nversion: 0.1.0\n",
        )
        .unwrap();
        let refused = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: Not_A_Name\n";
        fs::write(dir.join("chart/templates/refused.yaml"), refused).unwrap();
        let settings = Settings::resolve(
            Flags {
                kubeconfig: Some(PathBuf::from(kubeconfig)),
                namespace: Some("default".to_owned()),
                release: Some(format!("l8s-never-{}", std::process::id())),
                ..Flags::default()
            },
            File::default(),
            Dirs {
                config: dir.join("config"),
                cache: dir.join("cache"),
            },
        );
        let chart = dir.join("chart").display().to_string();
        let installed = helm_output(&settings, &["install", &settings.release, &chart]);
        let never = deployed_release(&settings);
        // Then a revision that deploys, of a chart with a catalog.
        fs::remove_file(dir.join("chart/templates/refused.yaml")).unwrap();
        fs::write(
            dir.join("chart/catalog.yaml"),
            "models:\n  - name: Older-GGUF\n",
        )
        .unwrap();
        // Declared by the chart's defaults alone, which Helm's release config leaves out.
        fs::write(dir.join("chart/values.yaml"), "models: [Older-GGUF]\n").unwrap();
        let upgraded = helm_output(&settings, &["upgrade", &settings.release, &chart]);
        let deployed = deployed_release(&settings);
        helm_output(&settings, &["uninstall", &settings.release]).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert!(installed.is_err(), "{installed:?}");
        assert!(matches!(never, Ok(None)), "{never:?}");
        upgraded.unwrap();
        let (_, values, catalog) = deployed.unwrap().unwrap();
        assert_eq!(catalog, "models:\n  - name: Older-GGUF\n");
        assert_eq!(values["models"], serde_json::json!(["Older-GGUF"]));
    }

    #[test]
    fn models_the_chart_declares_by_default_count_as_declared() {
        // Helm's release, as helm upgrade -o json writes it: config holds only what was set.
        let release = serde_json::json!({"manifest": "", "config": {"backend": "cpu"},
            "chart": {"values": {"models": ["Qwen3-0.6B-GGUF"], "backend": "vulkan"}}});
        let (_, values) = super::rendered(release.to_string().as_bytes()).unwrap();
        assert_eq!(values["models"], serde_json::json!(["Qwen3-0.6B-GGUF"]));
        // A list set at all replaces the chart's whole.
        let release = serde_json::json!({"manifest": "", "config": {"models": []},
            "chart": {"values": {"models": ["Qwen3-0.6B-GGUF"]}}});
        let (_, values) = super::rendered(release.to_string().as_bytes()).unwrap();
        assert_eq!(values["models"], serde_json::json!([]));
    }

    #[test]
    fn the_disk_refuses_only_the_models_an_upgrade_adds_past_its_free_space() {
        let disk = Path::new(K3S_STORAGE);
        assert_eq!(
            disk_verdict(disk, 10 << 30, Some(Taken { bytes: 60 << 30, at_most: None })),
            Err("the models this adds take 60.0 GiB, and the disk under /var/lib/rancher/k3s/storage has 10.0 GiB free: free some there, or declare fewer models".to_owned())
        );
        assert_eq!(
            disk_verdict(disk, 10 << 30, Some(Taken { bytes: 2 << 30, at_most: None })),
            Ok("the models this adds take 2.0 GiB, and the disk under /var/lib/rancher/k3s/storage has 10.0 GiB free".to_owned())
        );
        assert!(disk_verdict(disk, 1 << 30, None).is_ok());
    }

    #[test]
    fn memory_refuses_a_request_past_every_node_and_goes_on_without_nodes_to_read() {
        let gib = |n: f64| n * 1024f64.powi(3);
        let request = [("lemonade".to_owned(), gib(8.0), PodSpec::default())];
        // Rancher Desktop's WSL at half of 16 GB.
        let wsl = [node(
            "host-1",
            "6.6.87.2-microsoft-standard-WSL2",
            "7962012Ki",
        )];
        let refused = memory_verdict(&request, Ok(&wsl)).unwrap_err();
        assert!(
            refused.starts_with("lemonade's pod requests 8.0 GiB of memory, more than the allocatable memory of any Node it may run on, 7.6 GiB: "),
            "{refused}"
        );
        assert!(
            refused.contains("put memory=10GB, or more, under [wsl2]"),
            "{refused}"
        );
        let big = [node("host-1", "7.0.0-42-generic", "128Gi")];
        assert_eq!(
            memory_verdict(&request, Ok(&big)),
            Ok(vec![
                "lemonade's pod requests 8.0 GiB of memory; the largest Node it may run on allocates 128.0 GiB"
                    .to_owned()
            ])
        );
        // A namespace's admin may not list Nodes; the check says so and goes on.
        let forbidden = memory_verdict(&request, Err("nodes is forbidden".to_owned())).unwrap();
        assert_eq!(
            forbidden,
            vec!["l8s can't list Nodes, so it doesn't check Lemonade's memory request against them: nodes is forbidden".to_owned()]
        );
        assert!(
            memory_verdict(&[], Ok(&big)).unwrap()[0]
                .starts_with("Lemonade's pod requests no memory")
        );
    }

    #[cfg(unix)]
    #[test]
    fn memory_counts_only_the_nodes_lemonade_s_pod_may_run_on() {
        // The chart pins Lemonade to node, host-1, by name, and here to Nodes labeled zone=a.
        let requests = lemonade_requests(&rendered(
            &chart(),
            &["--set-json", r#"nodeSelector={"zone": "a"}"#],
        ));
        let zoned = |name: &str, allocatable: &str| {
            let mut zoned = node(name, "7.0.0-42-generic", allocatable);
            zoned.metadata.labels = Some([("zone".to_owned(), "a".to_owned())].into());
            zoned
        };
        let small = zoned("host-1", "4Gi");
        let big = zoned("host-2", "32Gi");
        let refused = memory_verdict(&requests, Ok(&[small, big.clone()])).unwrap_err();
        assert!(
            refused.starts_with("lemonade's pod requests 7.5 GiB of memory, more than the allocatable memory of any Node it may run on, 4.0 GiB: "),
            "{refused}"
        );
        let elsewhere = node("host-1", "7.0.0-42-generic", "64Gi");
        assert_eq!(
            memory_verdict(&requests, Ok(&[elsewhere, big.clone()])),
            Ok(vec![
                "lemonade's pod requests 7.5 GiB of memory; it may run on no Node l8s lists"
                    .to_owned()
            ])
        );
        let roomy = zoned("host-1", "16Gi");
        assert!(memory_verdict(&requests, Ok(&[roomy, big])).is_ok());

        // The scheduler's operators, on labels and the Node's name.
        let pod = |term: Value| -> PodSpec {
            serde_json::from_value(
                serde_json::json!({"containers": [], "affinity": {"nodeAffinity": {
                "requiredDuringSchedulingIgnoredDuringExecution": {"nodeSelectorTerms": [term]}}}}),
            )
            .unwrap()
        };
        let mut labeled = node("host-3", "7.0.0-42-generic", "8Gi");
        labeled.metadata.labels = Some(
            [
                ("gpus".to_owned(), "2".to_owned()),
                ("zone".to_owned(), "a".to_owned()),
            ]
            .into(),
        );
        let expression = |key: &str, operator: &str, values: &[&str]| {
            pod(
                serde_json::json!({"matchExpressions": [{"key": key, "operator": operator, "values": values}]}),
            )
        };
        for (term, runs) in [
            (expression("zone", "In", &["a", "b"]), true),
            (expression("zone", "NotIn", &["a"]), false),
            (expression("rack", "NotIn", &["a"]), true),
            (expression("zone", "Exists", &[]), true),
            (expression("zone", "DoesNotExist", &[]), false),
            (expression("gpus", "Gt", &["1"]), true),
            (expression("gpus", "Lt", &["2"]), false),
            (
                pod(
                    serde_json::json!({"matchFields": [{"key": "metadata.name", "operator": "NotIn", "values": ["host-3"]}]}),
                ),
                false,
            ),
            (pod(serde_json::json!({})), false),
        ] {
            assert_eq!(may_run_on(&term, &labeled), runs, "{term:?}");
        }
    }
}
