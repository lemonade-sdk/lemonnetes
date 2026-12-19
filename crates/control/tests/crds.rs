//! The chart's custom resource definitions, which must be control's own.

use std::fs;
use std::path::Path;

use control::crd::definitions;
use serde_json::Value;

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

/// Every integer below 64 bits in `schema` and under it, by path, with its format and bounds.
fn integers(
    schema: &Value,
    path: &str,
    found: &mut Vec<(String, String, Option<f64>, Option<f64>)>,
) {
    if !schema.is_object() {
        return;
    }
    if let Some(format) = schema["format"]
        .as_str()
        .filter(|f| f.contains("int") && !f.ends_with("64"))
    {
        found.push((
            path.to_owned(),
            format.to_owned(),
            schema["minimum"].as_f64(),
            schema["maximum"].as_f64(),
        ));
    }
    for (name, property) in schema["properties"].as_object().into_iter().flatten() {
        integers(property, &format!("{path}.{name}"), found);
    }
    integers(&schema["items"], &format!("{path}[]"), found);
    integers(
        &schema["additionalProperties"],
        &format!("{path}{{}}"),
        found,
    );
}

#[test]
fn the_api_server_refuses_every_integer_its_rust_type_cant_hold() {
    let mut found = Vec::new();
    for definition in definitions() {
        let definition = serde_json::to_value(definition).unwrap();
        let kind = definition["spec"]["names"]["kind"]
            .as_str()
            .unwrap()
            .to_owned();
        integers(
            &definition["spec"]["versions"][0]["schema"]["openAPIV3Schema"],
            &kind,
            &mut found,
        );
    }
    assert!(
        found
            .iter()
            .any(|(path, ..)| path == "Tool.spec.server.port"),
        "{found:?}"
    );
    for (path, format, minimum, maximum) in found {
        let (low, high) = match format.as_str() {
            "uint8" => (0.0, f64::from(u8::MAX)),
            "uint16" => (0.0, f64::from(u16::MAX)),
            "uint32" => (0.0, f64::from(u32::MAX)),
            "int8" => (f64::from(i8::MIN), f64::from(i8::MAX)),
            "int16" => (f64::from(i16::MIN), f64::from(i16::MAX)),
            "int32" => (f64::from(i32::MIN), f64::from(i32::MAX)),
            other => panic!("{path}: no bounds known for format {other}"),
        };
        assert!(
            minimum.is_some_and(|m| m >= low),
            "{path}: minimum {minimum:?} below {format}'s {low}"
        );
        assert!(
            maximum.is_some_and(|m| m <= high),
            "{path}: maximum {maximum:?} past {format}'s {high}"
        );
    }
}
