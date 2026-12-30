use serde_json::json;

use crate::fields::tests::checks;

use crate::fields::Route::*;
use crate::fields::tests::*;
use crate::fields::{MAX_ENTRIES, check};

#[test]
fn responses_are_never_stored() {
    let sent = sent(Responses, &json!({"model": "m", "input": "hi", "store": true}));
    assert_eq!(sent, json!({"model": "user.engine", "input": "hi", "store": false}));
}

#[test]
fn stored_state_is_refused_on_the_responses_api() {
    let stored = [
        r#"{"model": "m", "previous_response_id": "resp_1"}"#,
        r#"{"model": "m", "conversation": "conv_1"}"#,
        r#"{"model": "m", "input": [{"type": "item_reference", "id": "msg_1"}]}"#,
        r#"{"model": "m", "input": [{"id": "msg_1"}]}"#,
    ];
    checks(Responses, "$", "stored_state", &stored);
}

#[test]
fn input_items_with_their_content_are_served_and_other_types_refused() {
    let body = r#"{"model": "m", "input": [
        {"role": "user", "content": "hi"},
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
        {"type": "function_call_output", "call_id": "c", "output": "42"}
    ]}"#;
    assert_eq!(check_refused(Responses, body), "");
    let body = r#"{"model": "m", "input": [{"type": "image_generation_call", "id": "x"}]}"#;
    assert_eq!(check_refused(Responses, body), "unsupported_input");
}

#[test]
fn a_responses_request_llama_server_would_log_whole_as_it_refused_its_chat_request_is_refused_first() {
    let field = r#"{"model": "m", "input": "hi", $}"#;
    let refused = [
        r#""tools": ["secret"]"#,
        // llama-server logs the type of a tool it skips, as the request gave it.
        r#""tools": [{"type": "secret"}]"#,
        r#""tools": [{"type": "web_search_preview"}]"#,
        r#""tools": [{"type": "function", "description": "secret"}]"#,
        r#""tools": [{"type": "function", "name": 1, "description": "secret"}]"#,
        r#""tools": [{"type": "function", "name": "f", "description": null, "parameters": "secret"}]"#,
        r#""tools": [{"type": "\u0066unction", "name": "f", "defer_loading": "secret"}]"#,
        r#""tools": {"type": "function", "name": "secret"}"#,
        r#""tool_choice": "secret""#,
        r#""tool_choice": {"type": "secret"}"#,
        r#""extra_params": {"messages": [{"content": "secret"}]}"#,
        r#""extra_params": {"tools": [{"name": "secret"}]}"#,
        r#""extra_params": {"tool_choice": "secret"}"#,
        // llama-server names a chosen function the request doesn't supply once in its error.
        r#""tool_choice": {"type": "function", "function": {"name": "secret"}}"#,
        r#""extra_params": {"tool_choice": {"type": "function", "function": {"name": "secret"}}}"#,
        // It copies the tool choice on as it came, so it takes only the chat form.
        r#""tool_choice": {"type": "function", "name": "f"}"#,
    ];
    checks(Responses, field, "invalid_body", &refused);
    let input = r#"{"model": "m", "input": $}"#;
    let refused = [
        r#"[{"role": "user", "content": "hi", "tool_calls": [{"function": {"name": "f", "arguments": "secret"}}]}]"#,
        r#"[{"type": "message", "role": "assistant", "content": "hi", "tool_calls": "secret"}]"#,
    ];
    checks(Responses, input, "invalid_body", &refused);
    let fine = json!({
        "model": "m",
        "input": [
            {"role": "developer", "content": "Be brief."},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
            {"type": "function_call", "call_id": "1", "name": "f", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "1", "output": "42"},
        ],
        "tools": [
            {"type": "function", "name": "f", "description": "d", "parameters": {"type": "object"}, "strict": true, "defer_loading": false},
        ],
        "tool_choice": {"type": "function", "function": {"name": "f"}},
        "extra_params": {"min_p": 0.1},
    });
    assert_eq!(check_refused(Responses, &fine.to_string()), "");
    // extra_params' tools replace the request's own, for its tool choice too.
    let replaced = json!({
        "model": "m",
        "input": "hi",
        "tools": [{"type": "function", "name": "f"}],
        "tool_choice": {"type": "function", "function": {"name": "g"}},
        "extra_params": {"tools": [{"type": "function", "function": {"name": "g"}}]},
    });
    assert_eq!(check_refused(Responses, &replaced.to_string()), "");
    let choice = r#"{"model": "m", "input": "hi", "tool_choice": $, "tools": null}"#;
    checks(Responses, choice, "", &[r#""auto""#, r#""none""#, r#""required""#]);
}

/// A namespace of tools, as Codex sends an MCP server's.
const CODEX_TOOLS: &str = r#"[
    {"type": "function", "name": "shell", "parameters": {"type": "object"}},
    {"type": "namespace", "name": "mcp__l8s", "description": "the gateway's tools", "tools": [
        {"type": "function", "name": "run_code", "description": "Runs code.", "strict": false, "parameters": {"type": "object"}}
    ]}
]"#;

#[test]
fn a_namespaces_tools_reach_the_engine_as_functions_of_flat_names_and_so_do_their_calls() {
    let body = format!(
        r#"{{"model": "m", "tools": {CODEX_TOOLS}, "input": [
            {{"role": "user", "content": "run it"}},
            {{"type": "function_call", "call_id": "c1", "name": "run_code", "namespace": "mcp__l8s", "arguments": "{{}}"}},
            {{"type": "function_call", "call_id": "c2", "name": "shell", "arguments": "{{}}"}},
            {{"type": "function_call_output", "call_id": "c1", "output": "42"}}
        ]}}"#
    );
    let sent = sent(Responses, &serde_json::from_str(&body).unwrap());
    assert_eq!(
        sent["tools"],
        json!([
            {"type": "function", "name": "shell", "parameters": {"type": "object"}},
            {"type": "function", "name": "mcp__l8s__run_code", "description": "Runs code.", "strict": false, "parameters": {"type": "object"}}
        ])
    );
    assert_eq!(
        sent["input"][1],
        json!({"type": "function_call", "call_id": "c1", "name": "mcp__l8s__run_code", "arguments": "{}"})
    );
    assert_eq!(
        sent["input"][2],
        json!({"type": "function_call", "call_id": "c2", "name": "shell", "arguments": "{}"})
    );
    let checked = check(Responses, body.as_bytes()).unwrap();
    assert_eq!(
        checked.namespaced.of("mcp__l8s__run_code"),
        Some(("mcp__l8s", "run_code"))
    );
    assert_eq!(checked.namespaced.of("shell"), None);
}

#[test]
fn a_namespace_is_refused_unless_its_tools_are_named_functions_with_flat_names_of_their_own() {
    let field = r#"{"model": "m", "input": "hi", "tools": [$]}"#;
    let namespace =
        |name: &str, tools: &str| format!(r#"{{"type": "namespace", "name": "{name}", "tools": [{tools}]}}"#);
    let run = r#"{"type": "function", "name": "run"}"#;
    let refused = [
        namespace("mcp__l8s", r#"{"type": "web_search_preview"}"#),
        namespace("mcp__l8s", r#"{"type": "function", "name": 1}"#),
        namespace("mcp__l8s", &namespace("inner", run)),
        namespace("not a name", run),
        namespace(&"n".repeat(65), run),
        r#"{"type": "namespace", "name": "mcp", "tools": {}}"#.to_owned(),
        r#"{"type": "namespace", "tools": []}"#.to_owned(),
        // Two ways to one flat name, and a flat name a function already has.
        format!(
            "{}, {}",
            namespace("a__b", run),
            namespace("a", r#"{"type": "function", "name": "b__run"}"#)
        ),
        format!(
            r#"{}, {{"type": "function", "name": "mcp__run"}}"#,
            namespace("mcp", run)
        ),
    ];
    let refused: Vec<&str> = refused.iter().map(String::as_str).collect();
    checks(Responses, field, "invalid_body", &refused);
    checks(Responses, field, "", &[&namespace("mcp__l8s", run)]);
}

#[test]
fn a_namespaces_tools_count_toward_the_most_tools_a_request_holds() {
    let run = r#"{"type": "function", "name": "run"}"#;
    let tools = |count: usize| {
        let inner: Vec<String> = (0..count)
            .map(|i| run.replace("\"run\"", &format!("\"run{i}\"")))
            .collect();
        format!(
            r#"{{"model": "m", "input": "hi", "tools": [{{"type": "namespace", "name": "mcp", "tools": [{}]}}]}}"#,
            inner.join(",")
        )
    };
    assert_eq!(check_refused(Responses, &tools(MAX_ENTRIES)), "");
    assert_eq!(check_refused(Responses, &tools(MAX_ENTRIES + 1)), "invalid_body");
}

#[test]
fn a_namespaces_calls_in_the_input_reach_the_engine_flat_whatever_tools_the_request_offers() {
    let call =
        r#"{"type": "function_call", "call_id": "c1", "name": "run_code", "namespace": "mcp__l8s", "arguments": "{}"}"#;
    let flat = json!({"type": "function_call", "call_id": "c1", "name": "mcp__l8s__run_code", "arguments": "{}"});
    for tools in [
        "",
        r#""tools": [], "#,
        r#""tools": [{"type": "function", "name": "shell"}], "#,
    ] {
        let body = format!(r#"{{"model": "m", {tools}"input": [{call}]}}"#);
        let sent = sent(Responses, &serde_json::from_str(&body).unwrap());
        assert_eq!(sent["input"][0], flat, "{body}");
    }
}

#[test]
fn a_tool_choice_may_name_a_namespaces_function_by_its_flat_name() {
    let field = format!(r#"{{"model": "m", "input": "hi", "tools": {CODEX_TOOLS}, "tool_choice": $}}"#);
    let chosen = [
        r#"{"type": "function", "function": {"name": "mcp__l8s__run_code"}}"#,
        r#"{"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [{"type": "function", "function": {"name": "mcp__l8s__run_code"}}]}}"#,
    ];
    checks(Responses, &field, "", &chosen);
    checks(
        Responses,
        &field,
        "invalid_body",
        &[r#"{"type": "function", "function": {"name": "run_code"}}"#],
    );
}

#[test]
fn a_tool_choice_naming_a_namespaces_function_by_its_namespace_reaches_the_engine_by_its_flat_name() {
    let tools = format!(r#""tools": {CODEX_TOOLS}"#);
    let flat = json!({"type": "function", "function": {"name": "mcp__l8s__run_code"}});
    for (choice, sent_as) in [
        (
            r#"{"type": "function", "name": "run_code", "namespace": "mcp__l8s"}"#,
            flat.clone(),
        ),
        (
            r#"{"type": "function", "function": {"name": "run_code", "namespace": "mcp__l8s"}}"#,
            flat.clone(),
        ),
        (
            r#"{"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [{"type": "function", "name": "run_code", "namespace": "mcp__l8s"}, {"type": "function", "function": {"name": "shell"}}]}}"#,
            json!({"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [flat, {"type": "function", "function": {"name": "shell"}}]}}),
        ),
        (
            r#"{"type": "allowed_tools", "allowed_tools": {"mode": "required", "tools": [{"type": "function", "function": {"name": "run_code", "namespace": "mcp__l8s"}}]}}"#,
            json!({"type": "allowed_tools", "allowed_tools": {"mode": "required", "tools": [flat]}}),
        ),
    ] {
        let body = format!(r#"{{"model": "m", "input": "hi", {tools}, "tool_choice": {choice}}}"#);
        let sent = sent(Responses, &serde_json::from_str(&body).unwrap());
        assert_eq!(sent["tool_choice"], sent_as, "{choice}");
    }
    let absent = r#"{"type": "function", "name": "run_code", "namespace": "mcp__other"}"#;
    let body = format!(r#"{{"model": "m", "input": "hi", {tools}, "tool_choice": {absent}}}"#);
    assert_eq!(check_refused(Responses, &body), "invalid_body");
}

#[test]
fn a_namespace_is_refused_beside_extra_params_tools_which_replace_it() {
    // The engine gets extra_params' tools instead, so a call of one of the namespace's flat names
    // would go back to the client as a namespace's call it never offered.
    let body = format!(
        r#"{{"model": "m", "input": "hi", "tools": {CODEX_TOOLS}, "extra_params": {{"tools": [{{"type": "function", "function": {{"name": "mcp__l8s__run_code"}}}}]}}}}"#
    );
    assert_eq!(check_refused(Responses, &body), "invalid_body");
    let replaced = r#"{"model": "m", "input": "hi", "tools": [{"type": "function", "name": "shell"}], "extra_params": {"tools": [{"type": "function", "function": {"name": "shell"}}]}}"#;
    assert_eq!(check_refused(Responses, replaced), "");
}

#[test]
fn only_a_call_naming_its_namespace_is_renamed_each_time_and_once() {
    let body = format!(
        r#"{{"model": "m", "tools": {CODEX_TOOLS}, "input": [
            {{"type": "function_call", "call_id": "c1", "name": "run_code", "namespace": "mcp__l8s", "arguments": "{{}}"}},
            {{"type": "function_call_output", "call_id": "c1", "output": "1"}},
            {{"type": "function_call", "call_id": "c1", "name": "run_code", "namespace": "mcp__l8s", "arguments": "{{}}"}},
            {{"type": "function_call_output", "call_id": "c1", "output": "2"}},
            {{"type": "function_call", "call_id": "c2", "name": "mcp__l8s__run_code", "arguments": "{{}}"}}
        ]}}"#
    );
    let sent = sent(Responses, &serde_json::from_str(&body).unwrap());
    let flat = json!({"type": "function_call", "call_id": "c1", "name": "mcp__l8s__run_code", "arguments": "{}"});
    assert_eq!(sent["input"][0], flat);
    assert_eq!(sent["input"][2], flat);
    assert_eq!(
        sent["input"][1],
        json!({"type": "function_call_output", "call_id": "c1", "output": "1"})
    );
    assert_eq!(
        sent["input"][3],
        json!({"type": "function_call_output", "call_id": "c1", "output": "2"})
    );
    let already = json!({"type": "function_call", "call_id": "c2", "name": "mcp__l8s__run_code", "arguments": "{}"});
    assert_eq!(sent["input"][4], already);
}

#[test]
fn extra_params_tool_choice_may_name_a_namespaces_function_by_its_flat_name() {
    let body = format!(
        r#"{{"model": "m", "input": "hi", "tools": {CODEX_TOOLS}, "extra_params": {{"tool_choice": {{"type": "function", "function": {{"name": "mcp__l8s__run_code"}}}}}}}}"#
    );
    assert_eq!(check_refused(Responses, &body), "");
    let absent = body.replace("mcp__l8s__run_code", "mcp__other__run_code");
    assert_eq!(check_refused(Responses, &absent), "invalid_body");
}

#[test]
fn a_tool_choice_in_the_responses_apis_own_form_reaches_the_engine_in_chats_mixed_or_not() {
    let tools = format!(r#""tools": {CODEX_TOOLS}"#);
    let chat = |name: &str| json!({"type": "function", "function": {"name": name}});
    for (choice, sent_as) in [
        (r#"{"type": "function", "name": "shell"}"#.to_owned(), chat("shell")),
        (
            r#"{"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [{"type": "function", "name": "shell"}, {"type": "function", "name": "run_code", "namespace": "mcp__l8s"}]}}"#.to_owned(),
            json!({"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [chat("shell"), chat("mcp__l8s__run_code")]}}),
        ),
        (
            r#"{"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [{"type": "function", "function": {"name": "shell"}}, {"type": "function", "name": "mcp__l8s__run_code"}]}}"#.to_owned(),
            json!({"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [chat("shell"), chat("mcp__l8s__run_code")]}}),
        ),
    ] {
        let body = format!(r#"{{"model": "m", "input": "hi", {tools}, "tool_choice": {choice}}}"#);
        let sent = sent(Responses, &serde_json::from_str(&body).unwrap());
        assert_eq!(sent["tool_choice"], sent_as, "{choice}");
    }
}
