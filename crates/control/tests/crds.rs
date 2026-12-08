//! The chart's custom resource definitions, which must be control's own.

use std::fs;
use std::path::Path;

use control::crd::definitions;

#[test]
fn the_chart_s_custom_resource_definitions_are_control_s() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes/crds/l8s.yaml");
    let mut want = String::new();
    for definition in definitions() {
        want.push_str("---\n");
        want.push_str(&serde_json::to_string_pretty(&definition).unwrap());
        want.push('\n');
    }
    if std::env::var_os("L8S_BLESS").is_some() {
        fs::write(&path, &want).unwrap();
    }
    let have = fs::read_to_string(&path).unwrap().replace('\r', "");
    assert!(
        have == want,
        "{} differs from control's definitions: run this test with L8S_BLESS=1 to write them",
        path.display()
    );
}
