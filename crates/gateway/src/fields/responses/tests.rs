use serde_json::json;

use crate::fields::Route;

use crate::harness::*;

#[test]
fn responses_are_never_stored() {
    let sent = sent(
        Route::Responses,
        &json!({"model": "m", "input": "hi", "store": true}),
    );
    assert_eq!(
        sent,
        json!({"model": "user.engine", "input": "hi", "store": false})
    );
}

#[test]
fn stored_state_is_refused_on_the_responses_api() {
    for body in [
        r#"{"model": "m", "previous_response_id": "resp_1"}"#,
        r#"{"model": "m", "conversation": "conv_1"}"#,
        r#"{"model": "m", "input": [{"type": "item_reference", "id": "msg_1"}]}"#,
        r#"{"model": "m", "input": [{"id": "msg_1"}]}"#,
    ] {
        assert_eq!(
            check_refused(Route::Responses, body),
            "stored_state",
            "{body}"
        );
    }
}

#[test]
fn input_items_with_their_content_are_served_and_other_types_refused() {
    let body = r#"{"model": "m", "input": [
        {"role": "user", "content": "hi"},
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
        {"type": "function_call_output", "call_id": "c", "output": "42"}
    ]}"#;
    assert_eq!(check_refused(Route::Responses, body), "");
    let body = r#"{"model": "m", "input": [{"type": "image_generation_call", "id": "x"}]}"#;
    assert_eq!(check_refused(Route::Responses, body), "unsupported_input");
}

#[test]
fn a_responses_request_llama_server_would_log_whole_as_it_refused_its_chat_request_is_refused_first()
 {
    for (field, value) in [
        ("tools", r#"["secret"]"#),
        // llama-server logs the type of a tool it skips, as the request gave it.
        ("tools", r#"[{"type": "secret"}]"#),
        ("tools", r#"[{"type": "web_search_preview"}]"#),
        (
            "tools",
            r#"[{"type": "function", "description": "secret"}]"#,
        ),
        (
            "tools",
            r#"[{"type": "function", "name": 1, "description": "secret"}]"#,
        ),
        (
            "tools",
            r#"[{"type": "function", "name": "f", "description": null, "parameters": "secret"}]"#,
        ),
        (
            "tools",
            r#"[{"type": "\u0066unction", "name": "f", "defer_loading": "secret"}]"#,
        ),
        ("tools", r#"{"type": "function", "name": "secret"}"#),
        ("tool_choice", r#""secret""#),
        ("tool_choice", r#"{"type": "secret"}"#),
        (
            "input",
            r#"[{"role": "user", "content": "hi", "tool_calls": [{"function": {"name": "f", "arguments": "secret"}}]}]"#,
        ),
        (
            "input",
            r#"[{"type": "message", "role": "assistant", "content": "hi", "tool_calls": "secret"}]"#,
        ),
        ("extra_params", r#"{"messages": [{"content": "secret"}]}"#),
        ("extra_params", r#"{"tools": [{"name": "secret"}]}"#),
        ("extra_params", r#"{"tool_choice": "secret"}"#),
        // llama-server names a chosen function the request doesn't supply once in its error.
        (
            "tool_choice",
            r#"{"type": "function", "function": {"name": "secret"}}"#,
        ),
        (
            "extra_params",
            r#"{"tool_choice": {"type": "function", "function": {"name": "secret"}}}"#,
        ),
        // It copies the tool choice on as it came, so it takes only the chat form.
        ("tool_choice", r#"{"type": "function", "name": "f"}"#),
    ] {
        let body = format!(r#"{{"model": "m", "input": "hi", "{field}": {value}}}"#).replacen(
            r#""input": "hi", "input""#,
            r#""input""#,
            1,
        );
        assert_eq!(
            check_refused(Route::Responses, &body),
            "invalid_body",
            "{body}"
        );
    }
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
    assert_eq!(check_refused(Route::Responses, &fine.to_string()), "");
    // extra_params' tools replace the request's own, for its tool choice too.
    let replaced = json!({
        "model": "m",
        "input": "hi",
        "tools": [{"type": "function", "name": "f"}],
        "tool_choice": {"type": "function", "function": {"name": "g"}},
        "extra_params": {"tools": [{"type": "function", "function": {"name": "g"}}]},
    });
    assert_eq!(check_refused(Route::Responses, &replaced.to_string()), "");
    for choice in [json!("auto"), json!("none"), json!("required")] {
        let body = json!({"model": "m", "input": "hi", "tool_choice": choice, "tools": null});
        assert_eq!(
            check_refused(Route::Responses, &body.to_string()),
            "",
            "{body}"
        );
    }
}
