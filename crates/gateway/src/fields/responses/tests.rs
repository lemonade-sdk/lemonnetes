use serde_json::json;

use crate::fields::tests::checks;

use crate::fields::Route::*;
use crate::fields::tests::*;

#[test]
fn responses_are_never_stored() {
    let sent = sent(
        Responses,
        &json!({"model": "m", "input": "hi", "store": true}),
    );
    assert_eq!(
        sent,
        json!({"model": "user.engine", "input": "hi", "store": false})
    );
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
fn a_responses_request_llama_server_would_log_whole_as_it_refused_its_chat_request_is_refused_first()
 {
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
    checks(
        Responses,
        choice,
        "",
        &[r#""auto""#, r#""none""#, r#""required""#],
    );
}
