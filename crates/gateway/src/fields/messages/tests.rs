use serde_json::json;

use crate::fields::Route::*;
use crate::fields::check;
use crate::fields::tests::{checks, for_the_engine};
use crate::harness::*;

#[test]
fn messages_go_to_the_engine_as_they_came_but_for_the_model() {
    let body = json!({
        "model": "Qwen3-0.6B",
        "max_tokens": 64,
        "thinking": {"type": "enabled", "budget_tokens": 1024},
        "metadata": {"user_id": "alice"},
        "container": "container_1",
        "system": [{"type": "text", "text": "Be brief.", "cache_control": {"type": "ephemeral"}}],
        "messages": [{"role": "user", "content": [{"type": "document", "source": {"type": "text", "data": "42"}}]}]
    });
    assert_eq!(sent(Messages, &body), for_the_engine(&body));
}

#[test]
fn a_message_with_the_system_role_is_refused_in_the_words_claude_code_retries_on() {
    let body = r#"{"model": "m", "messages": [
        "not a message",
        {"role": "user", "content": "hi"},
        {"role": "system", "content": "Be brief."}
    ]}"#;
    let refusal = check(Messages, body.as_bytes()).err().unwrap();
    let message = refusal.message;
    assert_eq!(refusal.code, "system_role", "{message}");
    assert!(message.contains("Unexpected role"), "{message}");
    assert!(message.contains("input message role"), "{message}");
    let chat = r#"{"model": "m", "messages": [{"role": "system", "content": "Be brief."}]}"#;
    assert_eq!(check_refused(ChatCompletions, chat), "");
    let top = r#"{"model": "m", "system": "Be brief.", "messages": ["hi", 1]}"#;
    assert_eq!(check_refused(Messages, top), "");
}

#[test]
fn a_messages_type_or_role_lemonade_would_log_as_it_ignored_it_is_refused() {
    let content =
        r#"{"model": "m", "max_tokens": 8, "messages": [{"role": "user", "content": $}]}"#;
    let top = r#"{"model": "m", "max_tokens": 8, "messages": [], $}"#;
    let parts = json!([
        {"type": "text", "text": "hi"},
        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}},
        {"type": "document", "source": {"type": "text", "media_type": "text/plain", "data": "42"}},
        {"type": "tool_reference", "tool_name": "multiply"},
        {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERi0="}},
        {"type": "document", "source": {"type": "url", "url": "https://example.com/a.pdf"}},
        {"type": "document", "source": {"type": "content", "content": [{"type": "text", "text": "42"}]}},
        {"type": "tool_result", "tool_use_id": "1", "content": [{"type": "text", "text": "42"}, {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "AA=="}}]},
    ]);
    checks(Messages, content, "", &[r#""hi""#, &parts.to_string()]);
    let turns = json!({"model": "m", "max_tokens": 8, "system": [{"type": "text", "text": "Be brief.", "cache_control": {"type": "ephemeral"}}], "messages": [
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": [{"type": "thinking", "thinking": "t", "signature": "s"}, {"type": "redacted_thinking", "data": "d"}, {"type": "tool_use", "id": "1", "name": "f", "input": {}}]},
    ]});
    assert_eq!(check_refused(Messages, &turns.to_string()), "");
    let served = [
        r#""thinking": {"type": "enabled", "budget_tokens": 1024}"#,
        r#""container": "container_1""#,
        r#""thinking": {"type": "adaptive"}"#,
        r#""thinking": {"type": "disabled"}, "output_config": {"format": {"type": "json_schema", "schema": {"type": "object"}}}"#,
    ];
    checks(Messages, top, "", &served);
    let refused = [
        r#"[{"type": "secret"}]"#,
        r#"[{"text": "hi"}]"#,
        r#"[{"type": "tool_result", "tool_use_id": "1", "content": [{"type": "secret"}]}]"#,
        r#"[{"type": "image", "source": {"type": "base64", "media_type": "secret", "data": "AA=="}}]"#,
    ];
    checks(Messages, content, "invalid_body", &refused);
    let role =
        r#"{"model": "m", "max_tokens": 8, "messages": [{"role": "secret", "content": "hi"}]}"#;
    assert_eq!(check_refused(Messages, role), "invalid_body");
    let refused = [
        r#""system": [{"type": "secret"}]"#,
        r#""system": 7"#,
        r#""thinking": {"type": "secret"}"#,
        r#""output_config": {"format": {"type": "secret"}}"#,
    ];
    checks(Messages, top, "invalid_body", &refused);
}

#[test]
fn a_messages_tool_choice_lemonade_or_llama_server_would_log_is_refused() {
    let choice = r#"{"model": "m", "max_tokens": 8, "messages": [], "tools": [{"name": "f", "input_schema": {"type": "object"}}, {"name": "g"}], "tool_choice": $}"#;
    let served = [
        r#"{"type": "auto"}"#,
        r#"{"type": "any"}"#,
        r#"{"type": "none"}"#,
        r#"{"type": "tool", "name": "f"}"#,
        r#"{"type": "auto", "disable_parallel_tool_use": true}"#,
    ];
    checks(Messages, choice, "", &served);
    let refused = [
        r#"{"type": "secret"}"#,
        r#"{"type": "tool", "name": "secret"}"#,
        r#"{"type": "tool", "name": ""}"#,
        r#"{"type": "tool"}"#,
        r#""secret""#,
        r#"{"type": 7}"#,
    ];
    checks(Messages, choice, "invalid_body", &refused);
    let tools = r#"{"model": "m", "max_tokens": 8, "messages": [], "tools": $, "tool_choice": {"type": "tool", "name": "f"}}"#;
    checks(
        Messages,
        tools,
        "invalid_body",
        &["null", r#"[{"name": "f"}, {"name": "f"}]"#],
    );
}
