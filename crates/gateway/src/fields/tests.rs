use control::ThinkingSwitch;
use serde_json::{Value, json};

use super::Route::*;
use super::*;
use crate::fields::json::MAX_DEPTH;

pub(super) const CHATS: [Route; 3] = [ChatCompletions, Responses, Messages];

/// Checks each body, `around` with each `$` replaced by one of `fills`, is refused with `code`,
/// or passes if `code` is empty.
#[track_caller]
pub(super) fn checks(route: Route, around: &str, code: &str, fills: &[&str]) {
    for fill in fills {
        let body = around.replace('$', fill);
        assert_eq!(check_refused(route, &body), code, "{route:?} {body}");
    }
}

/// `body` as it goes on to its engine if nothing in it changes but the model.
pub(super) fn for_the_engine(body: &Value) -> Value {
    let mut sent = body.clone();
    sent["model"] = json!("user.engine");
    sent
}

#[test]
fn a_body_built_before_its_engine_was_known_names_the_engine_it_goes_to_and_nothing_else_changes() {
    let body = json!({"model": "m", "messages": [], "temperature": 0.2}).to_string();
    for route in CHATS {
        let checked = check(route, body.as_bytes()).unwrap();
        let mut built: Value = serde_json::from_slice(&checked.body_for("user.first")).unwrap();
        let late = for_engine(route, &checked.body_for(""), "user.replacement", None).unwrap();
        let late: Value = serde_json::from_slice(&late).unwrap();
        built["model"] = json!("user.replacement");
        assert_eq!(late, built, "{route:?}");
    }
}

#[test]
fn a_requests_chat_template_arguments_take_only_enable_thinking() {
    let around = r#"{"model": "m", "chat_template_kwargs": $}"#;
    let refused = [
        r#"{"preserve_thinking": true}"#,
        r#"{"enable_thinking": true, "preserve_thinking": true}"#,
        r#"{"enable_thinking": "true"}"#,
        r#""enable_thinking""#,
        r#"{"enable_thinking": null}"#,
        "[true]",
        "[]",
    ];
    let served = [r#"{"enable_thinking": true}"#, r#"{"enable_thinking": false}"#, "{}"];
    for route in CHATS {
        checks(route, around, "template_argument", &refused);
        checks(route, around, "", &served);
    }
}

#[test]
fn operator_fields_are_refused_on_every_route() {
    let field = r#"{"model": "m", "input": "hi", "$": 1}"#;
    let cache = r#"{"model": "m", "input": "hi", "cache_prompt": $}"#;
    let fields = [
        "cache_prompt",
        "n_cache_reuse",
        "ctx_size",
        "n_ctx",
        "lora",
        "llamacpp_args",
    ];
    for route in CHATS {
        checks(route, field, "operator_field", &fields);
        checks(route, cache, "operator_field", &["false"]);
        checks(route, cache, "", &["true"]);
    }
}

#[test]
fn a_slot_a_request_picks_is_dropped_and_the_request_goes_on_on_every_route() {
    for route in Route::ALL.into_iter().filter(|route| *route != Route::Transcriptions) {
        let (body, plain) = if CHATS.contains(&route) {
            (
                r#"{"model": "m", "input": "hi", "messages": [], "id_slot": 2, "seed": 7}"#,
                r#"{"model": "m", "input": "hi", "messages": []}"#,
            )
        } else {
            (r#"{"model": "m", "id_slot": 2}"#, r#"{"model": "m"}"#)
        };
        let checked = check(route, body.as_bytes()).unwrap_or_else(|refusal| panic!("{route:?}: {refusal:?}"));
        assert_eq!(checked.dropped, Some("id_slot"), "{route:?}");
        let sent: Value = serde_json::from_slice(&checked.body_for("user.engine")).unwrap();
        assert!(sent.get("id_slot").is_none(), "{route:?}: {sent}");
        if CHATS.contains(&route) {
            assert_eq!(sent["seed"], 7, "{route:?}");
        }
        assert_eq!(check(route, plain.as_bytes()).unwrap().dropped, None, "{route:?}");
    }
}

#[test]
fn a_body_sent_on_is_allocated_for_what_it_holds_not_what_came_in() {
    let store = "x".repeat(15 << 20);
    let body = format!(r#"{{"model": "m", "input": "hi", "store": "{store}"}}"#);
    let sent = check(Responses, body.as_bytes()).unwrap();
    let sent = sent.body_for("user.engine");
    let want = br#"{"model":"user.engine","input":"hi","store":false}"#;
    assert_eq!(sent, want);
    let capacity = sent.capacity();
    assert!(capacity < 4096, "{capacity} bytes allocated");
}

#[test]
fn extra_params_meet_the_top_levels_rules_and_other_nested_copies_pass_inert() {
    let extra = r#"{"model": "m", "input": "hi", "extra_params": $}"#;
    let operator = [
        r#"{"id_slot": 0}"#,
        r#"{"cache_prompt": false}"#,
        r#"{"n_cache_reuse": 256}"#,
        r#"{"lora": [{"id": 0, "scale": 1}]}"#,
        r#"{"llamacpp_args": "-np 1"}"#,
    ];
    let out_of_range = [r#"{"n_cmpl": 2}"#, r#"{"n_probs": 1000}"#];
    let template = [
        r#"{"chat_template_kwargs": {"tools": []}}"#,
        r#"{"chat_template_kwargs": {"enable_thinking": true}}"#,
    ];
    let served = [r#"{"seed": 7, "min_p": 0.1, "cache_prompt": true}"#, "[1]"];
    let twice = [r#"{"id_slot": 0, "id_slot": 1}"#];
    let kwargs = r#"{"model": "m", "input": "hi", "chat_template_kwargs": $}"#;
    // llama-server reads these only at the top level, or in extra_params.
    let nested = [
        r#""messages": [{"role": "user", "content": "hi", "id_slot": 0}]"#,
        r#""metadata": {"n_cmpl": 2}"#,
        r#""stream_options": {"cache_prompt": false}"#,
    ];
    for route in CHATS {
        checks(route, extra, "operator_field", &operator);
        checks(route, extra, "field_out_of_range", &out_of_range);
        checks(route, extra, "duplicate_field", &twice);
        checks(route, extra, "template_argument", &template);
        checks(route, extra, "", &served);
        checks(route, kwargs, "template_argument", &[r#"{"id_slot": 0}"#]);
        checks(route, r#"{"model": "m", "input": "hi", $}"#, "", &nested);
    }
}

#[test]
fn a_body_nested_deeper_than_max_depth_is_refused_on_every_route_by_a_scan_without_recursion() {
    let nested = |depth: usize| {
        let (open, close) = ("[".repeat(depth - 1), "]".repeat(depth - 1));
        format!(r#"{{"model": "m", "messages": [], "input": "hi", "x": {open}{close}}}"#)
    };
    for route in Route::ALL.into_iter().filter(|&r| r != Transcriptions) {
        let within = check_refused(route, &nested(MAX_DEPTH));
        assert!(within != "nesting_too_deep", "{route:?}");
        let served = route.served().is_none();
        assert!(!served || within.is_empty(), "{route:?}: {within}");
        for depth in [MAX_DEPTH + 1, 100_000] {
            let code = check_refused(route, &nested(depth));
            assert_eq!(code, "nesting_too_deep", "{route:?} {depth}");
        }
    }
    let (squares, curlies) = ("[".repeat(1000), "{".repeat(1000));
    let quoted = format!(r#"{{"model": "m", "x": "{squares}\"{curlies}", "y": [{{}}]}}"#);
    assert_eq!(within_depth(quoted.as_bytes()), Ok(()), "brackets in text");
    // A small stack holds the scan of a million levels.
    let deep = "[".repeat(1_000_000);
    let scan = std::thread::Builder::new().stack_size(32 << 10);
    let scanned = scan.spawn(move || within_depth(deep.as_bytes()).map_err(|r| r.code));
    assert_eq!(scanned.unwrap().join().unwrap(), Err("nesting_too_deep"));
}

#[test]
fn a_body_without_a_model_or_not_an_object_or_json_or_with_a_field_twice_or_too_many_is_refused() {
    let many: Vec<_> = (0..=MAX_FIELDS).map(|i| format!(r#","f{i}":0"#)).collect();
    let twice = r#"{"model": "m", "temperature": 0, "temperature": 1}"#;
    for (body, code) in [
        (r#"{"messages": []}"#.to_owned(), "missing_model"),
        ("[1]".to_owned(), "invalid_body"),
        ("{".to_owned(), "invalid_json"),
        (twice.to_owned(), "duplicate_field"),
        (format!(r#"{{"model": "m"{}}}"#, many.concat()), "too_many_fields"),
    ] {
        assert_eq!(check_refused(ChatCompletions, &body), code, "{code}");
    }
}

#[test]
fn a_grammar_which_llama_server_prints_whole_if_it_cant_parse_it_is_refused() {
    let grammar = r#""grammar": "root ::= \"secret""#;
    for (route, around) in [
        (ChatCompletions, r#"{"model": "m", "messages": [], $}"#),
        (Responses, r#"{"model": "m", "input": "hi", $}"#),
        (Responses, r#"{"model": "m", "input": "hi", "extra_params": {$}}"#),
    ] {
        checks(route, around, "unsupported_input", &[grammar]);
    }
}

#[test]
fn an_array_of_more_entries_than_any_client_sends_is_refused_before_it_is_read_into_memory() {
    // 16 MiB of empty objects: over 5 million entries, each of which the gateway would keep in
    // a list of up to 32 bytes an entry, past the body's own size.
    let empties = format!("[{}{{}}]", "{},".repeat((16 << 20) / 3));
    let chat = [
        r#"{"model": "m", "messages": [], "tools": $}"#,
        r#"{"model": "m", "messages": [], "tool_choice": {"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": $}}}"#,
    ];
    let responses = [
        r#"{"model": "m", "input": "hi", "tools": $}"#,
        r#"{"model": "m", "input": "hi", "extra_params": {"tools": $}}"#,
    ];
    let messages = [
        r#"{"model": "m", "max_tokens": 8, "messages": [], "tools": $}"#,
        r#"{"model": "m", "max_tokens": 8, "messages": [], "system": $}"#,
    ];
    for (route, arounds) in [(ChatCompletions, chat), (Responses, responses), (Messages, messages)] {
        for around in arounds {
            let body = around.replacen('$', &empties, 1);
            let refusal = check(route, body.as_bytes()).err().unwrap();
            let message = refusal.message;
            assert_eq!(refusal.code, "invalid_body", "{around}: {message}");
            assert!(message.contains("at most 10,000"), "{message}");
        }
    }
    let most = vec![r#"{"type": "text", "text": "a"}"#; MAX_ENTRIES].join(",");
    let body = format!(r#"{{"model": "m", "max_tokens": 8, "messages": [], "system": [{most}]}}"#);
    assert_eq!(check_refused(Messages, &body), "");
}

#[test]
fn a_body_of_many_small_values_takes_no_more_than_its_size_and_deep_nesting_is_refused() {
    let numbers = format!(r#"{{"model": "m", "stop": [{}0]}}"#, "0,".repeat(4 << 20));
    let checked = check(ChatCompletions, numbers.as_bytes()).unwrap();
    assert!(matches!(&checked.body, Body::Json(fields) if fields.len() == 2));
    assert!(checked.body_for("user.engine").len() < numbers.len() + 64);
    let items = r#"{"role": "user"},"#.repeat(1 << 18);
    let items = format!(r#"{{"model": "m", "input": [{items}{{"role": "user"}}]}}"#);
    assert_eq!(check_refused(Responses, &items), "");
}

#[test]
fn a_body_offers_tools_only_with_at_least_one() {
    for (tools, offers) in [
        (r#", "tools": [{"name": "ls"}]"#, true),
        (r#", "tools": [ ]"#, false),
        (", \"tools\": [\n\t\r ]", false),
        (r#", "tools": null"#, false),
        (r#", "tools": {}"#, false),
        ("", false),
    ] {
        let body = format!(r#"{{"model": "m", "messages": []{tools}}}"#);
        let checked = check(Messages, body.as_bytes()).unwrap();
        assert_eq!(checked.tools, offers, "{body}");
    }
    // Nearly the largest body the gateway reads, 16 MiB: 8 million elements, which a list of
    // their raw values would hold in 128 MiB, are counted, not kept, and refused.
    let zeros = vec!["0"; ((16 << 20) - 64) / 2].join(",");
    let body = format!(r#"{{"model": "m", "messages": [], "tools": [{zeros}]}}"#);
    let message = check(Messages, body.as_bytes()).err().unwrap().message;
    assert!(message.contains("at most 10,000"), "{message}");
}

#[test]
fn a_field_the_gateway_doesnt_read_goes_on_raw_even_past_f64s_range() {
    let checked = check(ChatCompletions, br#"{"model":"m","store":[5e2207]}"#).unwrap();
    let want = br#"{"model":"user.engine","store":[5e2207]}"#;
    assert_eq!(checked.body_for("user.engine"), want);
}

pub(super) fn sent(route: Route, body: &Value) -> Value {
    let bytes = body.to_string();
    let checked = check(route, bytes.as_bytes()).unwrap();
    serde_json::from_slice(&checked.body_for("user.engine")).unwrap()
}

/// What reaches an engine of a model whose thinking is optional, with Qwen3.6's card's sampling.
pub(super) fn sent_switching(route: Route, body: &Value) -> Value {
    let switch = ThinkingSwitch {
        off: json!({"temperature": 0.7, "top_p": 0.8, "presence_penalty": 1.5})
            .as_object()
            .unwrap()
            .clone(),
        on: json!({"temperature": 1.0, "top_p": 0.95, "presence_penalty": 1.5})
            .as_object()
            .unwrap()
            .clone(),
    };
    let bytes = body.to_string();
    let checked = check(route, bytes.as_bytes()).unwrap();
    let sent = checked.body_for("user.engine");
    serde_json::from_slice(&for_engine(route, &sent, "user.engine", Some(&switch)).unwrap()).unwrap()
}

pub(super) fn check_refused(route: Route, body: &str) -> &'static str {
    match check(route, body.as_bytes()) {
        Ok(_) => "",
        Err(refusal) => refusal.code,
    }
}

pub(super) fn form(boundary: &str, parts: &[(&str, Option<&str>, &[u8])]) -> Bytes {
    let mut out = Vec::new();
    for (name, file, data) in parts {
        out.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"").as_bytes());
        if let Some(file) = file {
            out.extend_from_slice(format!("; filename=\"{file}\"\r\nContent-Type: audio/wav").as_bytes());
        }
        out.extend_from_slice(b"\r\n\r\n");
        out.extend_from_slice(data);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    Bytes::from(out)
}

pub(super) async fn form_refused(content_type: Option<&str>, body: Bytes) -> &'static str {
    match check_form(Route::Transcriptions, content_type, body).await {
        Ok(_) => "",
        Err(refusal) => refusal.code,
    }
}

/// llama-server's timings, as it adds them to an answer's last event or, with
/// `timings_per_token`, to every event.
pub(super) const TIMINGS: &str = r#"{"cache_n":2092,"prompt_n":1,"prompt_ms":17.0,"prompt_per_token_ms":17.0,"prompt_per_second":58.8,"predicted_n":3,"predicted_ms":30.1,"predicted_per_token_ms":10.0,"predicted_per_second":99.7}"#;
