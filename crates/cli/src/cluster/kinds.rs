//! Host kinds made from what joined hosts report: hosts of the same hardware share a kind, named
//! for its GPU's product, else its family, else `cpu`.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::Node;
use serde_json::{Map, Value, json};

use crate::cluster::grow::HOST_KIND;
use crate::cmd::node::Admission;
use crate::host::hardware::{HARDWARE, Report};

/// The device plugin's resources, `amd.com/gpu`, or with its product naming, such as
/// `amd.com/gpu-pro-w7900`.
const GPU_RESOURCE: &str = "amd.com/gpu";

/// What joined hosts that no kind labels yet need: their kinds, by name, new or `existing`, and
/// each one's Node and kind; and the Nodes that joined but no cluster admin admitted, which serve
/// nothing.
#[derive(Debug, Default, PartialEq)]
pub struct Joined {
    pub kinds: Map<String, Value>,
    pub labels: Vec<(String, String)>,
    pub unadmitted: Vec<String>,
}

/// The host kinds and labels for each of `nodes`, but `server`, that reports its hardware, has no
/// kind yet, and was admitted, its admission in `admitted`, by Node name: a kind of `existing`,
/// hostKinds as the release has them, if one is the same,
/// else a new one.
pub fn joined(
    nodes: &[Node],
    server: &str,
    existing: &Map<String, Value>,
    admitted: &BTreeMap<String, Admission>,
) -> Result<Joined, String> {
    let mut found = Joined::default();
    let mut named: Map<String, Value> = existing.clone();
    let mut sorted: Vec<&Node> = nodes.iter().collect();
    sorted.sort_by_key(|node| node.metadata.name.clone());
    for node in sorted {
        let Some(name) = node.metadata.name.as_deref().filter(|name| *name != server) else {
            continue;
        };
        let annotations = node.metadata.annotations.clone().unwrap_or_default();
        let labels = node.metadata.labels.clone().unwrap_or_default();
        let Some(text) = annotations.get(HARDWARE) else {
            continue;
        };
        if labels.contains_key(HOST_KIND) {
            continue;
        }
        if !is_admitted(node, admitted) {
            found.unadmitted.push(name.to_owned());
            continue;
        }
        let report: Report = serde_json::from_str(text).map_err(|e| {
            format!("Node {name}'s hardware report, its annotation {HARDWARE}, isn't one l8s join writes ({e}), so l8s makes no host kind of it: rejoin it with l8s join, or give hostKinds in a values file")
        })?;
        report.check(name)?;
        let kind = kind_of(name, node, &report)?;
        let label = if let Some((same, _)) = named.iter().find(|(_, other)| **other == kind) {
            same.clone()
        } else {
            let base = base_name(&kind, &report);
            let mut label = base.clone();
            if named.contains_key(&label) {
                label = format!("{base}-{}g", report.gpu_memory_mib.unwrap_or(0) >> 10);
            }
            let mut n = 2;
            while named.contains_key(&label) {
                label = format!("{base}-{n}");
                n += 1;
            }
            named.insert(label.clone(), kind.clone());
            found.kinds.insert(label.clone(), kind);
            label
        };
        found.labels.push((name.to_owned(), label));
    }
    Ok(found)
}

/// Whether `node` is admitted: `admitted` holds the join ID it reports and its UID, so a Node made
/// again under its name isn't.
fn is_admitted(node: &Node, admitted: &BTreeMap<String, Admission>) -> bool {
    Admission::of(node).is_some_and(|admission| {
        admitted.get(node.metadata.name.as_deref().unwrap_or_default()) == Some(&admission)
    })
}

/// The Nodes that joined, reporting their hardware, with no kind and not admitted, by name.
pub fn unadmitted(nodes: &[Node], admitted: &BTreeMap<String, Admission>) -> Vec<String> {
    let mut names: Vec<String> = nodes
        .iter()
        .filter(|node| {
            node.metadata
                .annotations
                .as_ref()
                .is_some_and(|a| a.contains_key(HARDWARE))
                && !node
                    .metadata
                    .labels
                    .as_ref()
                    .is_some_and(|l| l.contains_key(HOST_KIND))
                && !is_admitted(node, admitted)
        })
        .filter_map(|node| node.metadata.name.clone())
        .collect();
    names.sort();
    names
}

/// The GPUs `node`'s device plugin offers, by resource, each with a count.
pub fn offered(node: &Node) -> Vec<(String, u64)> {
    node.status
        .as_ref()
        .and_then(|status| status.allocatable.as_ref())
        .into_iter()
        .flatten()
        .filter(|(resource, _)| {
            resource.as_str() == GPU_RESOURCE || resource.starts_with(&format!("{GPU_RESOURCE}-"))
        })
        .filter_map(|(resource, count)| Some((resource.clone(), count.0.parse::<u64>().ok()?)))
        .filter(|(_, count)| *count > 0)
        .collect()
}

/// The kind a host of `report` on Node `name`, `node`, takes: its backend, the device plugin's
/// resource and count its Node offers, its render group, and its GPU memory.
fn kind_of(name: &str, node: &Node, report: &Report) -> Result<Value, String> {
    if report.backend == "cpu" {
        return Ok(json!({"backend": "cpu", "devices": null}));
    }
    let offered = offered(node);
    let [(resource, count)] = offered.as_slice() else {
        return Err(format!(
            "Node {name} reports a GPU, but its device plugin offers {}: install AMD's device plugin for every host, as several-hosts.md step 3 does, or give hostKinds in a values file",
            if offered.is_empty() {
                "none".to_owned()
            } else {
                format!("{} kinds of it", offered.len())
            }
        ));
    };
    if *count > 16 {
        return Err(format!(
            "Node {name}'s device plugin offers {count} of {resource}, more than a host has, so l8s makes no host kind of it: give hostKinds in a values file"
        ));
    }
    let mut kind = Map::new();
    kind.insert("backend".to_owned(), json!(report.backend));
    kind.insert("devices".to_owned(), json!({resource.clone(): count}));
    if let Some(gid) = report.render_gid {
        kind.insert("deviceGroups".to_owned(), json!([gid]));
    }
    if let Some(mib) = report.gpu_memory_mib {
        kind.insert("gpuMemoryMiB".to_owned(), json!(mib));
    }
    Ok(Value::Object(kind))
}

/// A kind's name: its GPU's product, as the device plugin names its resource, else its family,
/// else `gpu` or `cpu`.
fn base_name(kind: &Value, report: &Report) -> String {
    let resource = kind
        .get("devices")
        .and_then(Value::as_object)
        .and_then(|devices| devices.keys().next().cloned())
        .unwrap_or_default();
    match resource.strip_prefix(&format!("{GPU_RESOURCE}-")) {
        Some(product) => product.to_owned(),
        None if report.backend == "cpu" => "cpu".to_owned(),
        None => report.family.clone().unwrap_or_else(|| "gpu".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::join::JOIN_ID;

    fn node(name: &str, report: &str, gpus: &[(&str, &str)], kind: Option<&str>) -> Node {
        let allocatable: Map<String, Value> = gpus
            .iter()
            .map(|(resource, count)| ((*resource).to_owned(), json!(count)))
            .collect();
        let mut labels = Map::new();
        if let Some(kind) = kind {
            labels.insert(HOST_KIND.to_owned(), json!(kind));
        }
        serde_json::from_value(json!({
            "metadata": {"name": name, "uid": format!("uid-{name}"), "annotations": {HARDWARE: report, JOIN_ID: format!("id-{name}")}, "labels": labels},
            "status": {"allocatable": allocatable},
        }))
        .unwrap()
    }

    fn admission(join_id: &str, uid: &str) -> Admission {
        Admission {
            join_id: join_id.to_owned(),
            uid: uid.to_owned(),
        }
    }

    /// Every host but `except`, admitted with its own join ID and UID.
    fn admitted(except: &[&str]) -> BTreeMap<String, Admission> {
        (2..=6)
            .map(|n| format!("host-{n}"))
            .filter(|name| !except.contains(&name.as_str()))
            .map(|name| {
                let admitted = admission(&format!("id-{name}"), &format!("uid-{name}"));
                (name, admitted)
            })
            .collect()
    }

    const HALO: &str =
        r#"{"backend":"vulkan","family":"gfx1151","renderGid":992,"gpuMemoryMiB":64042}"#;

    #[test]
    fn hosts_of_the_same_hardware_share_a_kind_named_for_its_product_or_family() {
        let nodes = [
            node("server", HALO, &[("amd.com/gpu", "1")], None),
            node("host-2", HALO, &[("amd.com/gpu", "1")], None),
            node("host-3", HALO, &[("amd.com/gpu", "1")], None),
            node("host-4", r#"{"backend":"cpu"}"#, &[], None),
            node(
                "host-5",
                r#"{"backend":"vulkan","family":"gfx1100","renderGid":993,"gpuMemoryMiB":49136}"#,
                &[("amd.com/gpu-pro-w7900", "1"), ("amd.com/gpu-780m", "0")],
                None,
            ),
            node("host-6", HALO, &[("amd.com/gpu", "1")], Some("halo")),
        ];
        let found = joined(&nodes, "server", &Map::new(), &admitted(&[])).unwrap();
        assert_eq!(
            Value::Object(found.kinds),
            json!({
                "gfx1151": {"backend": "vulkan", "devices": {"amd.com/gpu": 1}, "deviceGroups": [992], "gpuMemoryMiB": 64042},
                "cpu": {"backend": "cpu", "devices": null},
                "pro-w7900": {"backend": "vulkan", "devices": {"amd.com/gpu-pro-w7900": 1}, "deviceGroups": [993], "gpuMemoryMiB": 49136},
            })
        );
        assert_eq!(
            found.labels,
            [
                ("host-2", "gfx1151"),
                ("host-3", "gfx1151"),
                ("host-4", "cpu"),
                ("host-5", "pro-w7900")
            ]
            .map(|(node, kind)| (node.to_owned(), kind.to_owned()))
        );
    }

    #[test]
    fn a_host_takes_an_existing_kind_of_its_hardware_and_a_new_name_for_other_hardware() {
        let existing = json!({
            "halo": {"backend": "vulkan", "devices": {"amd.com/gpu": 1}, "deviceGroups": [992], "gpuMemoryMiB": 64042},
            "gfx1151": {"backend": "rocm", "family": "gfx1151"},
        });
        let existing = existing.as_object().unwrap();
        let smaller =
            r#"{"backend":"vulkan","family":"gfx1151","renderGid":992,"gpuMemoryMiB":32768}"#;
        let nodes = [
            node("host-2", HALO, &[("amd.com/gpu", "1")], None),
            node("host-3", smaller, &[("amd.com/gpu", "1")], None),
        ];
        let found = joined(&nodes, "server", existing, &admitted(&[])).unwrap();
        assert_eq!(found.kinds.keys().collect::<Vec<_>>(), ["gfx1151-32g"]);
        assert_eq!(
            found.labels,
            [("host-2", "halo"), ("host-3", "gfx1151-32g")]
                .map(|(node, kind)| (node.to_owned(), kind.to_owned()))
        );
    }

    #[test]
    fn a_host_no_cluster_admin_admitted_takes_no_kind_and_is_named() {
        let nodes = [
            node("host-2", HALO, &[("amd.com/gpu", "1")], None),
            node("host-3", HALO, &[("amd.com/gpu", "1")], None),
            node("host-4", HALO, &[("amd.com/gpu", "1")], None),
            node("host-5", HALO, &[("amd.com/gpu", "1")], None),
        ];
        // host-3 joined with host-2's token, under its own name; host-4 was never admitted; host-5's
        // Node was made again, under its name, reporting the join ID admitted for the one before.
        let mut admitted = admitted(&["host-4"]);
        admitted.insert("host-3".to_owned(), admission("id-host-2", "uid-host-3"));
        admitted.insert(
            "host-5".to_owned(),
            admission("id-host-5", "uid-of-the-node-before"),
        );
        let found = joined(&nodes, "server", &Map::new(), &admitted).unwrap();
        assert_eq!(found.labels, [("host-2".to_owned(), "gfx1151".to_owned())]);
        assert_eq!(found.unadmitted, ["host-3", "host-4", "host-5"]);
    }

    #[test]
    fn a_report_no_real_host_makes_makes_no_kind() {
        for (report, gpus, refused) in [
            ("not json", vec![], "isn't one l8s join writes"),
            (
                r#"{"backend":"vulkan","trust":["finance"]}"#,
                vec![],
                "isn't one l8s join writes",
            ),
            (r#"{"backend":"rocm"}"#, vec![], "backend rocm"),
            (HALO, vec![], "offers none"),
            (HALO, vec![("amd.com/gpu", "64")], "64 of amd.com/gpu"),
        ] {
            let nodes = [node("host-2", report, &gpus, None)];
            let error = joined(&nodes, "server", &Map::new(), &admitted(&[])).unwrap_err();
            assert!(error.contains(refused), "{error}");
            assert!(error.contains("host-2"), "{error}");
        }
    }
}
