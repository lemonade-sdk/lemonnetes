//! A host's GPU hardware, as `l8s join` reports it on its own Node and `l8s install` reads its own:
//! each GPU's family, from amdgpu's compute driver, KFD, under sysfs.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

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
