use serde_json::{Value, json};

use crate::fields::{Route, check};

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
    let mut expected = body.clone();
    expected["model"] = json!("user.engine");
    assert_eq!(sent(Route::Messages, &body), expected);
}

#[test]
fn a_message_with_the_system_role_is_refused_in_the_words_claude_code_retries_on() {
    let body = r#"{"model": "m", "messages": [
        "not a message",
        {"role": "user", "content": "hi"},
        {"role": "system", "content": "Be brief."}
    ]}"#;
    let refusal = check(Route::Messages, body.as_bytes()).err().unwrap();
    assert_eq!(refusal.code, "system_role");
    assert!(
        refusal.message.contains("Unexpected role"),
        "{}",
        refusal.message
    );
    assert!(
        refusal.message.contains("input message role"),
        "{}",
        refusal.message
    );
    let chat = r#"{"model": "m", "messages": [{"role": "system", "content": "Be brief."}]}"#;
    assert_eq!(check_refused(Route::ChatCompletions, chat), "");
    let top = r#"{"model": "m", "system": "Be brief.", "messages": ["hi", 1]}"#;
    assert_eq!(check_refused(Route::Messages, top), "");
}

#[test]
fn a_messages_type_or_role_lemonade_would_log_as_it_ignored_it_is_refused() {
    let message = |content: Value| json!({"model": "m", "max_tokens": 8, "messages": [{"role": "user", "content": content}]});
    let fine = [
        message(json!("hi")),
        message(json!([
            {"type": "text", "text": "hi"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}},
            {"type": "document", "source": {"type": "text", "media_type": "text/plain", "data": "42"}},
            {"type": "tool_reference", "tool_name": "multiply"},
            {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERi0="}},
            {"type": "document", "source": {"type": "url", "url": "https://example.com/a.pdf"}},
            {"type": "document", "source": {"type": "content", "content": [{"type": "text", "text": "42"}]}},
            {"type": "tool_result", "tool_use_id": "1", "content": [{"type": "text", "text": "42"}, {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "AA=="}}]},
        ])),
        json!({"model": "m", "max_tokens": 8, "system": [{"type": "text", "text": "Be brief.", "cache_control": {"type": "ephemeral"}}], "messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": [{"type": "thinking", "thinking": "t", "signature": "s"}, {"type": "redacted_thinking", "data": "d"}, {"type": "tool_use", "id": "1", "name": "f", "input": {}}]},
        ]}),
        json!({"model": "m", "max_tokens": 8, "messages": [], "thinking": {"type": "enabled", "budget_tokens": 1024}}),
        json!({"model": "m", "max_tokens": 8, "messages": [], "container": "container_1"}),
        json!({"model": "m", "max_tokens": 8, "messages": [], "thinking": {"type": "adaptive"}}),
        json!({"model": "m", "max_tokens": 8, "messages": [], "thinking": {"type": "disabled"}, "output_config": {"format": {"type": "json_schema", "schema": {"type": "object"}}}}),
    ];
    for body in fine {
        assert_eq!(
            check_refused(Route::Messages, &body.to_string()),
            "",
            "{body}"
        );
    }
    let refused_bodies = [
        message(json!([{"type": "secret"}])),
        message(json!([{"text": "hi"}])),
        message(
            json!([{"type": "tool_result", "tool_use_id": "1", "content": [{"type": "secret"}]}]),
        ),
        message(
            json!([{"type": "image", "source": {"type": "base64", "media_type": "secret", "data": "AA=="}}]),
        ),
        json!({"model": "m", "max_tokens": 8, "messages": [{"role": "secret", "content": "hi"}]}),
        json!({"model": "m", "max_tokens": 8, "messages": [], "system": [{"type": "secret"}]}),
        json!({"model": "m", "max_tokens": 8, "messages": [], "system": 7}),
        json!({"model": "m", "max_tokens": 8, "messages": [], "thinking": {"type": "secret"}}),
        json!({"model": "m", "max_tokens": 8, "messages": [], "output_config": {"format": {"type": "secret"}}}),
    ];
    for body in refused_bodies {
        assert_eq!(
            check_refused(Route::Messages, &body.to_string()),
            "invalid_body",
            "{body}"
        );
    }
}

#[test]
fn a_messages_tool_choice_lemonade_or_llama_server_would_log_is_refused() {
    let tools = json!([{"name": "f", "input_schema": {"type": "object"}}, {"name": "g"}]);
    for choice in [
        json!({"type": "auto"}),
        json!({"type": "any"}),
        json!({"type": "none"}),
        json!({"type": "tool", "name": "f"}),
        json!({"type": "auto", "disable_parallel_tool_use": true}),
    ] {
        let body = json!({"model": "m", "max_tokens": 8, "messages": [], "tools": tools, "tool_choice": choice});
        assert_eq!(
            check_refused(Route::Messages, &body.to_string()),
            "",
            "{body}"
        );
    }
    for (tools, choice) in [
        (tools.clone(), json!({"type": "secret"})),
        (tools.clone(), json!({"type": "tool", "name": "secret"})),
        (tools.clone(), json!({"type": "tool", "name": ""})),
        (tools.clone(), json!({"type": "tool"})),
        (json!(null), json!({"type": "tool", "name": "f"})),
        (
            json!([{"name": "f"}, {"name": "f"}]),
            json!({"type": "tool", "name": "f"}),
        ),
        (tools.clone(), json!("secret")),
        (tools.clone(), json!({"type": 7})),
    ] {
        let body = json!({"model": "m", "max_tokens": 8, "messages": [], "tools": tools, "tool_choice": choice});
        assert_eq!(
            check_refused(Route::Messages, &body.to_string()),
            "invalid_body",
            "{body}"
        );
    }
}
