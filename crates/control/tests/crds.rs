//! The chart's custom resource definitions, which must be control's own.

use std::fs;
use std::path::Path;

use control::crd::{Class, SessionSpec, definitions};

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

#[test]
fn every_integer_has_a_format_the_api_server_checks() {
    let text = serde_json::to_string(&definitions()).unwrap();
    let formats: Vec<&str> = text
        .split("\"format\":\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .filter(|format| format.contains("int"))
        .collect();
    assert!(
        formats.iter().all(|f| ["int32", "int64"].contains(f)),
        "{formats:?}"
    );
}

#[test]
fn every_kind_is_in_category_l8s_for_kubectl_get_l8s() {
    for definition in definitions() {
        assert_eq!(
            definition.spec.names.categories,
            Some(vec!["l8s".to_owned()]),
            "{}",
            definition.spec.names.kind
        );
    }
}

#[test]
fn a_class_reads_back_as_it_is_written_and_a_session_names_only_one_that_isnt_the_default() {
    for (class, text) in [
        (Class::Interactive, "interactive"),
        (Class::Completion, "completion"),
        (Class::Agent, "agent"),
        (Class::Background, "background"),
    ] {
        assert_eq!(class.as_str(), text);
        assert_eq!(text.parse(), Ok(class));
        let session = SessionSpec {
            class,
            ..serde_json::from_value(
                serde_json::json!({"label": [], "expiresAt": "2027-01-01T00:00:00Z"}),
            )
            .unwrap()
        };
        let written = serde_json::to_value(session).unwrap();
        let named = written.get("class").and_then(|c| c.as_str());
        assert_eq!(named, (class != Class::default()).then_some(text));
    }
    assert!("Agent".parse::<Class>().is_err());
}
