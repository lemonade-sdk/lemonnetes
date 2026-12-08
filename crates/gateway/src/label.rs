//! The data label every answer carries, in the `L8s-Label` header: version 1 of the schema in
//! the chart's `label.schema.json`, shaped like the MCP `_meta` data-label convention.
//! `confidentiality` lists the tags the answer was cleared at, in ascending order: only someone
//! cleared for every one of them may read it. An empty list is public data. `integrity` is always
//! `untrusted`, since model output can be steered by its input.

use policy::Label;
use serde_json::json;

pub const HEADER: &str = "l8s-label";

/// The label's tags, joined by commas, as the gateway's metrics name them.
pub fn tags(label: &Label) -> String {
    label
        .tags()
        .map(policy::Tag::as_str)
        .collect::<Vec<_>>()
        .join(",")
}

pub fn header_value(label: &Label) -> String {
    let tags: Vec<&str> = label.tags().map(policy::Tag::as_str).collect();
    json!({"version": 1, "confidentiality": tags, "integrity": "untrusted"}).to_string()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::Value;

    use super::*;

    #[test]
    fn version_1_lists_the_tags_in_order() {
        let value: Value =
            serde_json::from_str(&header_value(&Label::new(["legal", "finance"]))).unwrap();
        assert_eq!(
            value,
            json!({"version": 1, "confidentiality": ["finance", "legal"], "integrity": "untrusted"})
        );
    }

    #[test]
    fn public_data_has_no_tags() {
        let value: Value = serde_json::from_str(&header_value(&Label::public())).unwrap();
        assert_eq!(value["confidentiality"], json!([]));
    }

    #[test]
    fn the_header_has_the_fields_and_constants_of_the_charts_schema() {
        let schema: Value = serde_json::from_str(include_str!(
            "../../../deploy/chart/lemonnetes/label.schema.json"
        ))
        .unwrap();
        let value: Value = serde_json::from_str(&header_value(&Label::new(["finance"]))).unwrap();
        let fields: BTreeSet<&String> = value.as_object().unwrap().keys().collect();
        let properties = schema["properties"].as_object().unwrap();
        assert_eq!(fields, properties.keys().collect());
        for required in schema["required"].as_array().unwrap() {
            assert!(fields.contains(&required.as_str().unwrap().to_owned()));
        }
        for (field, rule) in properties {
            if let Some(constant) = rule.get("const") {
                assert_eq!(&value[field], constant, "{field}");
            }
        }
        assert!(
            value["confidentiality"]
                .as_array()
                .unwrap()
                .iter()
                .all(Value::is_string)
        );
    }
}
