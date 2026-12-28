use serde_json::{Value, json};

use super::*;
use crate::harness::*;

#[test]
fn a_body_built_before_its_engine_was_known_names_the_engine_it_goes_to_and_nothing_else_changes() {
    let body = json!({"model": "m", "messages": [], "temperature": 0.2});
    for route in [Route::ChatCompletions, Route::Responses, Route::Messages] {
        let bytes = body.to_string();
        let checked = check(route, bytes.as_bytes()).unwrap();
        let built: Value = serde_json::from_slice(&checked.body_for("user.first")).unwrap();
        let sent: Value = serde_json::from_slice(
            &for_engine(route, &checked.body_for(""), "user.replacement", None).unwrap(),
        )
        .unwrap();
        let mut expected = built.clone();
        expected["model"] = json!("user.replacement");
        assert_eq!(sent, expected, "{route:?}");
    }
}

#[test]
fn a_requests_chat_template_arguments_take_only_enable_thinking() {
    for route in [Route::ChatCompletions, Route::Responses, Route::Messages] {
        for kwargs in [
            r#"{"preserve_thinking": true}"#,
            r#"{"enable_thinking": true, "preserve_thinking": true}"#,
            r#"{"enable_thinking": "true"}"#,
            r#""enable_thinking""#,
        ] {
            let body = format!(r#"{{"model": "m", "chat_template_kwargs": {kwargs}}}"#);
            assert_eq!(check_refused(route, &body), "template_argument", "{kwargs}");
        }
        for kwargs in [
            r#"{"enable_thinking": true}"#,
            r#"{"enable_thinking": false}"#,
        ] {
            let body = format!(r#"{{"model": "m", "chat_template_kwargs": {kwargs}}}"#);
            assert_eq!(check_refused(route, &body), "", "{kwargs}");
        }
    }
}

#[test]
fn operator_fields_are_refused_on_every_route() {
    for route in [Route::ChatCompletions, Route::Responses, Route::Messages] {
        for field in [
            "id_slot",
            "cache_prompt",
            "n_cache_reuse",
            "ctx_size",
            "n_ctx",
            "lora",
            "llamacpp_args",
        ] {
            let body = format!(r#"{{"model": "m", "input": "hi", "{field}": 1}}"#);
            assert_eq!(check_refused(route, &body), "operator_field", "{field}");
        }
        for (value, code) in [("false", "operator_field"), ("true", "")] {
            let body = format!(r#"{{"model": "m", "input": "hi", "cache_prompt": {value}}}"#);
            assert_eq!(check_refused(route, &body), code, "cache_prompt {value}");
        }
    }
}

#[test]
fn a_body_sent_on_is_allocated_for_what_it_holds_not_what_came_in() {
    let body = format!(
        r#"{{"model": "m", "input": "hi", "store": "{}"}}"#,
        "x".repeat(15 << 20)
    );
    let checked = check(Route::Responses, body.as_bytes()).unwrap();
    let sent = checked.body_for("user.engine");
    assert_eq!(
        sent,
        br#"{"model":"user.engine","input":"hi","store":false}"#.to_vec()
    );
    assert!(
        sent.capacity() < 4096,
        "{} bytes allocated",
        sent.capacity()
    );
}

#[test]
fn extra_params_meet_the_top_levels_rules_and_other_nested_copies_pass_inert() {
    for route in [Route::ChatCompletions, Route::Responses, Route::Messages] {
        for (extra, code) in [
            (r#"{"id_slot": 0}"#, "operator_field"),
            (r#"{"cache_prompt": false}"#, "operator_field"),
            (r#"{"n_cache_reuse": 256}"#, "operator_field"),
            (r#"{"lora": [{"id": 0, "scale": 1}]}"#, "operator_field"),
            (r#"{"llamacpp_args": "-np 1"}"#, "operator_field"),
            (r#"{"n_cmpl": 2}"#, "field_out_of_range"),
            (r#"{"n_probs": 1000}"#, "field_out_of_range"),
            (r#"{"id_slot": 0, "id_slot": 1}"#, "duplicate_field"),
            (r#"{"seed": 7, "min_p": 0.1, "cache_prompt": true}"#, ""),
            ("[1]", ""),
            (
                r#"{"chat_template_kwargs": {"tools": []}}"#,
                "template_argument",
            ),
            (
                r#"{"chat_template_kwargs": {"enable_thinking": true}}"#,
                "template_argument",
            ),
        ] {
            let body = format!(r#"{{"model": "m", "input": "hi", "extra_params": {extra}}}"#);
            assert_eq!(check_refused(route, &body), code, "{extra}");
        }
        // A template argument other than enable_thinking is refused for itself.
        let kwargs = r#"{"model": "m", "input": "hi", "chat_template_kwargs": {"id_slot": 0}}"#;
        assert_eq!(check_refused(route, kwargs), "template_argument");
        // llama-server reads these only at the top level, or in extra_params.
        for nested in [
            r#""messages": [{"role": "user", "content": "hi", "id_slot": 0}]"#,
            r#""metadata": {"n_cmpl": 2}"#,
            r#""stream_options": {"cache_prompt": false}"#,
        ] {
            let body = format!(r#"{{"model": "m", "input": "hi", {nested}}}"#);
            assert_eq!(check_refused(route, &body), "", "{nested}");
        }
    }
}

#[test]
fn a_body_nested_deeper_than_max_depth_is_refused_on_every_route_by_a_scan_without_recursion() {
    let nested = |depth: usize| {
        format!(
            r#"{{"model": "m", "messages": [], "input": "hi", "x": {}{}}}"#,
            "[".repeat(depth - 1),
            "]".repeat(depth - 1)
        )
    };
    for route in Route::ALL {
        if route == Route::Transcriptions {
            continue;
        }
        let served = route.served().is_none();
        let within = check_refused(route, &nested(MAX_DEPTH));
        assert!(within != "nesting_too_deep", "{route:?}");
        assert!(!served || within.is_empty(), "{route:?}: {within}");
        for depth in [MAX_DEPTH + 1, 100_000] {
            assert_eq!(
                check_refused(route, &nested(depth)),
                "nesting_too_deep",
                "{route:?} {depth}"
            );
        }
    }
    let quoted = format!(
        r#"{{"model": "m", "x": "{}\"{}", "y": [{{}}]}}"#,
        "[".repeat(1000),
        "{".repeat(1000)
    );
    assert_eq!(within_depth(quoted.as_bytes()), Ok(()), "brackets in text");
    // A small stack holds the scan of a million levels.
    let deep = "[".repeat(1_000_000);
    let scanned = std::thread::Builder::new()
        .stack_size(32 << 10)
        .spawn(move || within_depth(deep.as_bytes()).map_err(|r| r.code))
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(scanned, Err("nesting_too_deep"));
}

#[test]
fn a_body_without_a_model_or_not_an_object_or_not_json_is_refused() {
    assert_eq!(
        check_refused(Route::ChatCompletions, r#"{"messages": []}"#),
        "missing_model"
    );
    assert_eq!(check_refused(Route::ChatCompletions, "[1]"), "invalid_body");
    assert_eq!(check_refused(Route::ChatCompletions, "{"), "invalid_json");
}

#[test]
fn a_field_given_twice_or_too_many_fields_are_refused() {
    assert_eq!(
        check_refused(
            Route::ChatCompletions,
            r#"{"model": "m", "temperature": 0, "temperature": 1}"#
        ),
        "duplicate_field"
    );
    let many = (0..=MAX_FIELDS)
        .map(|i| format!(r#","f{i}":0"#))
        .collect::<Vec<_>>()
        .concat();
    let body = format!(r#"{{"model": "m"{many}}}"#);
    assert_eq!(
        check_refused(Route::ChatCompletions, &body),
        "too_many_fields"
    );
}

#[test]
fn a_grammar_which_llama_server_prints_whole_if_it_cant_parse_it_is_refused() {
    for (route, body) in [
        (
            Route::ChatCompletions,
            json!({"model": "m", "messages": [], "grammar": "root ::= \"secret"}),
        ),
        (
            Route::Responses,
            json!({"model": "m", "input": "hi", "grammar": "root ::= \"secret"}),
        ),
        (
            Route::Responses,
            json!({"model": "m", "input": "hi", "extra_params": {"grammar": "root ::= \"secret"}}),
        ),
    ] {
        assert_eq!(
            check_refused(route, &body.to_string()),
            "unsupported_input",
            "{body}"
        );
    }
}

#[test]
fn an_array_of_more_entries_than_any_client_sends_is_refused_before_it_is_read_into_memory() {
    // 16 MiB of empty objects: over 5 million entries, each of which the gateway would keep in
    // a list of up to 32 bytes an entry, past the body's own size.
    let empties = format!("[{}{{}}]", "{},".repeat((16 << 20) / 3));
    let allowed = format!(
        r#"{{"type": "allowed_tools", "allowed_tools": {{"mode": "auto", "tools": {empties}}}}}"#
    );
    for (route, body) in [
        (
            Route::ChatCompletions,
            format!(r#"{{"model": "m", "messages": [], "tools": {empties}}}"#),
        ),
        (
            Route::ChatCompletions,
            format!(r#"{{"model": "m", "messages": [], "tool_choice": {allowed}}}"#),
        ),
        (
            Route::Responses,
            format!(r#"{{"model": "m", "input": "hi", "tools": {empties}}}"#),
        ),
        (
            Route::Responses,
            format!(r#"{{"model": "m", "input": "hi", "extra_params": {{"tools": {empties}}}}}"#),
        ),
        (
            Route::Messages,
            format!(r#"{{"model": "m", "max_tokens": 8, "messages": [], "tools": {empties}}}"#),
        ),
        (
            Route::Messages,
            format!(r#"{{"model": "m", "max_tokens": 8, "messages": [], "system": {empties}}}"#),
        ),
    ] {
        let refusal = check(route, body.as_bytes()).err().unwrap();
        assert_eq!(refusal.code, "invalid_body", "{}", refusal.message);
        assert!(
            refusal.message.contains("at most 10,000"),
            "{}",
            refusal.message
        );
    }
    let most = vec![r#"{"type": "text", "text": "a"}"#; MAX_ENTRIES].join(",");
    let body = format!(r#"{{"model": "m", "max_tokens": 8, "messages": [], "system": [{most}]}}"#);
    assert_eq!(check_refused(Route::Messages, &body), "");
}

#[test]
fn a_body_of_many_small_values_takes_no_more_than_its_size_and_deep_nesting_is_refused() {
    let numbers = format!(r#"{{"model": "m", "stop": [{}0]}}"#, "0,".repeat(4 << 20));
    let checked = check(Route::ChatCompletions, numbers.as_bytes()).unwrap();
    assert!(matches!(&checked.body, Body::Json(fields) if fields.len() == 2));
    assert!(checked.body_for("user.engine").len() < numbers.len() + 64);
    let items = format!(
        r#"{{"model": "m", "input": [{}{{"role": "user"}}]}}"#,
        r#"{"role": "user"},"#.repeat(1 << 18)
    );
    assert_eq!(check_refused(Route::Responses, &items), "");
    let deep = format!(
        r#"{{"model": "m", "messages": {}{}}}"#,
        "[".repeat(10_000),
        "]".repeat(10_000)
    );
    assert_eq!(
        check_refused(Route::ChatCompletions, &deep),
        "nesting_too_deep"
    );
}

#[test]
fn a_body_offers_tools_only_with_at_least_one() {
    for (body, tools) in [
        (
            r#"{"model": "m", "messages": [], "tools": [{"name": "ls"}]}"#,
            true,
        ),
        (r#"{"model": "m", "messages": [], "tools": [ ]}"#, false),
        (
            "{\"model\": \"m\", \"messages\": [], \"tools\": [\n\t\r ]}",
            false,
        ),
        (r#"{"model": "m", "messages": [], "tools": null}"#, false),
        (r#"{"model": "m", "messages": [], "tools": {}}"#, false),
        (r#"{"model": "m", "messages": []}"#, false),
    ] {
        assert_eq!(
            check(Route::Messages, body.as_bytes()).unwrap().tools,
            tools,
            "{body}"
        );
    }
    // Nearly the largest body the gateway reads, 16 MiB: 8 million elements, which a list of
    // their raw values would hold in 128 MiB, are counted, not kept, and refused.
    let zeros = vec!["0"; ((16 << 20) - 64) / 2].join(",");
    let body = format!(r#"{{"model": "m", "messages": [], "tools": [{zeros}]}}"#);
    let refusal = check(Route::Messages, body.as_bytes()).err().unwrap();
    assert!(
        refusal.message.contains("at most 10,000"),
        "{}",
        refusal.message
    );
}

#[test]
fn a_field_the_gateway_doesnt_read_goes_on_raw_even_past_f64s_range() {
    let checked = check(Route::ChatCompletions, br#"{"model":"m","store":[5e2207]}"#).unwrap();
    assert_eq!(
        checked.body_for("user.engine"),
        br#"{"model":"user.engine","store":[5e2207]}"#
    );
}
