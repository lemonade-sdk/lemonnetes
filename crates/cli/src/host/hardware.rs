//! A host's GPU hardware, as `l8s join` reports it on its own Node and `l8s install` reads its own:
//! each GPU's family, from amdgpu's compute driver, KFD, under sysfs.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The annotation `l8s join` writes on its host's own Node, with its kubelet's credential: its
/// `Report`, as JSON.
pub const HARDWARE: &str = "l8s.lemonade-server.ai/hardware";

/// A host's GPU hardware, as `l8s join` reports it: what a host kind of it takes. Its kubelet may
/// write anything here, so `check` bounds it before it names or sizes a kind, and it decides only
/// which untagged engines the host gets: tags are a cluster admin's alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Report {
    /// `vulkan` with a GPU, else `cpu`; `rocm` is a cluster admin's choice, in values.
    pub backend: String,
    /// Its GPUs' one family, such as `gfx1151`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// The group that may open its GPU's device files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_gid: Option<u32>,
    /// The GPU memory engines may take, in MiB, as the chart's `gpuMemoryMiB`.
    #[serde(
        default,
        rename = "gpuMemoryMiB",
        skip_serializing_if = "Option::is_none"
    )]
    pub gpu_memory_mib: Option<u64>,
}

impl Report {
    /// This host's, from `sysfs`, with `render_gid`, its render group, if it has one.
    pub fn this(sysfs: &Path, render_gid: Option<u32>) -> Self {
        let found = families(sysfs);
        let gpu = !found.is_empty();
        Report {
            backend: if gpu { "vulkan" } else { "cpu" }.to_owned(),
            family: (found.len() == 1)
                .then(|| found.into_iter().next())
                .flatten(),
            render_gid: render_gid.filter(|_| gpu),
            gpu_memory_mib: crate::cluster::live::gpu_memory_mib(sysfs).filter(|_| gpu),
        }
    }

    /// Refuses a report no real host makes, as Node `node`'s: an unknown backend, a family that
    /// isn't one, the root group, or GPU memory past a terabyte.
    pub fn check(&self, node: &str) -> Result<(), String> {
        let refused = |field: &str, why: &str| {
            Err(format!(
                "Node {node}'s hardware report, its annotation {HARDWARE}, gives {field}, which {why}, so l8s makes no host kind of it: rejoin it with l8s join, or give hostKinds in a values file"
            ))
        };
        if !["vulkan", "cpu"].contains(&self.backend.as_str()) {
            return refused(&format!("backend {}", self.backend), "isn't vulkan or cpu");
        }
        if let Some(family) = &self.family {
            let digits = family.strip_prefix("gfx").unwrap_or_default();
            if !(3..=4).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
                return refused(
                    &format!("family {family}"),
                    "isn't a GPU family, such as gfx1151",
                );
            }
        }
        if self.render_gid == Some(0) {
            return refused("render group 0", "is root's");
        }
        if let Some(mib) = self.gpu_memory_mib
            && !(1..=1 << 20).contains(&mib)
        {
            return refused(&format!("gpuMemoryMiB {mib}"), "is past what a GPU has");
        }
        if self.backend == "cpu" && (self.family.is_some() || self.gpu_memory_mib.is_some()) {
            return refused("a GPU's family or memory on the CPU", "no host has");
        }
        Ok(())
    }
}

/// The families of this host's GPUs, such as `gfx1151`, each once, from KFD's topology under
/// `sysfs`: a node with SIMDs is a GPU, whose `gfx_target_version`, such as 110501, is its major
/// version, then its minor and stepping, each two decimal digits, which the name gives in hex.
pub fn families(sysfs: &Path) -> BTreeSet<String> {
    let Ok(nodes) = fs::read_dir(sysfs.join("class/kfd/kfd/topology/nodes")) else {
        return BTreeSet::new();
    };
    nodes
        .filter_map(|node| {
            let properties = fs::read_to_string(node.ok()?.path().join("properties")).ok()?;
            let field = |name: &str| {
                properties.lines().find_map(|line| {
                    line.strip_prefix(name)?
                        .strip_prefix(' ')?
                        .trim()
                        .parse::<u64>()
                        .ok()
                })
            };
            field("simd_count").filter(|count| *count > 0)?;
            let version = field("gfx_target_version").filter(|version| *version > 0)?;
            Some(format!(
                "gfx{}{:x}{:x}",
                version / 10_000,
                version / 100 % 100,
                version % 100
            ))
        })
        .collect()
}

/// The one GPU family of this host under `sysfs`, for a `ROCm` build, which holds one family's
/// runtime; refusing none or several.
pub fn one_family(sysfs: &Path) -> Result<String, String> {
    let found = families(sysfs);
    let mut each = found.iter();
    match (each.next(), each.next()) {
        (Some(family), None) => Ok(family.clone()),
        (None, _) => Err("this host has no GPU that amdgpu's compute driver lists, so it has no family for a ROCm build: give hostKinds in a values file, as several-hosts.md step 5 says".to_owned()),
        (Some(_), Some(_)) => Err(format!(
            "this host's GPUs are of several families, {}, and a ROCm build holds one: give hostKinds in a values file, as several-hosts.md step 5 says",
            found.into_iter().collect::<Vec<_>>().join(", ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strix_halo_s_gpu_is_of_family_gfx1151_and_a_cpu_host_has_none() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        assert_eq!(
            families(&fixtures.join("sysfs-strix-halo")),
            BTreeSet::from(["gfx1151".to_owned()])
        );
        assert_eq!(
            one_family(&fixtures.join("sysfs-strix-halo")).unwrap(),
            "gfx1151"
        );
        assert!(families(&fixtures.join("sysfs-cpu")).is_empty());
        assert!(
            one_family(&fixtures.join("sysfs-cpu"))
                .unwrap_err()
                .contains("no GPU")
        );
        assert!(families(&fixtures.join("absent")).is_empty());
    }

    #[test]
    fn a_host_reports_its_gpu_and_the_server_refuses_reports_no_real_host_makes() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let halo = Report::this(&fixtures.join("sysfs-strix-halo"), Some(992));
        assert_eq!(
            halo,
            Report {
                backend: "vulkan".to_owned(),
                family: Some("gfx1151".to_owned()),
                render_gid: Some(992),
                gpu_memory_mib: Some(64_042),
            }
        );
        assert_eq!(
            serde_json::to_string(&halo).unwrap(),
            r#"{"backend":"vulkan","family":"gfx1151","renderGid":992,"gpuMemoryMiB":64042}"#
        );
        halo.check("host-2").unwrap();
        let cpu = Report::this(&fixtures.join("sysfs-cpu"), Some(992));
        assert_eq!(serde_json::to_string(&cpu).unwrap(), r#"{"backend":"cpu"}"#);
        cpu.check("host-3").unwrap();
        for (bad, field) in [
            (
                Report {
                    backend: "cuda".to_owned(),
                    ..halo.clone()
                },
                "backend cuda",
            ),
            (
                Report {
                    family: Some("gfx11511".to_owned()),
                    ..halo.clone()
                },
                "family gfx11511",
            ),
            (
                Report {
                    family: Some("rm -rf".to_owned()),
                    ..halo.clone()
                },
                "family rm -rf",
            ),
            (
                Report {
                    render_gid: Some(0),
                    ..halo.clone()
                },
                "render group 0",
            ),
            (
                Report {
                    gpu_memory_mib: Some(1 << 30),
                    ..halo.clone()
                },
                "gpuMemoryMiB 1073741824",
            ),
            (
                Report {
                    backend: "cpu".to_owned(),
                    ..halo.clone()
                },
                "on the CPU",
            ),
        ] {
            let refused = bad.check("host-2").unwrap_err();
            assert!(refused.contains(field), "{refused}");
            assert!(
                refused.starts_with("Node host-2's hardware report"),
                "{refused}"
            );
        }
        assert!(
            serde_json::from_str::<Report>(r#"{"backend":"vulkan","trust":"finance"}"#).is_err()
        );
    }

    #[test]
    fn a_family_s_name_gives_its_minor_version_and_stepping_in_hex() {
        let sysfs = std::env::temp_dir().join(format!("l8s-kfd-{}", std::process::id()));
        for (node, version) in [("0", 90_010), ("1", 100_300), ("2", 0)] {
            let dir = sysfs.join("class/kfd/kfd/topology/nodes").join(node);
            fs::create_dir_all(&dir).unwrap();
            let simds = if version == 0 { 0 } else { 64 };
            fs::write(
                dir.join("properties"),
                format!("simd_count {simds}\ngfx_target_version {version}\n"),
            )
            .unwrap();
        }
        assert_eq!(
            families(&sysfs),
            BTreeSet::from(["gfx1030".to_owned(), "gfx90a".to_owned()])
        );
        assert!(one_family(&sysfs).unwrap_err().contains("gfx1030, gfx90a"));
        fs::remove_dir_all(&sysfs).unwrap();
    }
}
