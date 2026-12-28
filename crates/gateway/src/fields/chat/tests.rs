use serde_json::{Value, json};

use crate::fields::Route::*;
use crate::fields::tests::{CHATS, checks, for_the_engine};
use crate::fields::{MAX_ENTRIES, check};
use crate::harness::*;

#[test]
fn chat_goes_to_the_engine_as_it_came_but_for_the_model() {
    let body = br#"{"model": "Qwen3-0.6B", "messages": []}"#;
    assert_eq!(check(ChatCompletions, body).unwrap().model, "Qwen3-0.6B");
    for body in [
        json!({"model": "Qwen3-0.6B", "messages": [], "temperature": 0}),
        json!({"model": "m", "messages": [], "cache_salt": "s", "n_discard": -1}),
    ] {
        assert_eq!(sent(ChatCompletions, &body), for_the_engine(&body));
    }
}

#[test]
fn a_chat_request_asking_for_several_answers_or_many_alternatives_per_token_is_refused() {
    let around = r#"{"model": "m", "messages": [], $}"#;
    let refused = [
        r#""n": 4"#,
        r#""n": 0"#,
        r#""n": "1""#,
        r#""n_cmpl": 2"#,
        r#""best_of": 2"#,
        r#""top_logprobs": 21"#,
        r#""top_logprobs": -1"#,
        r#""top_logprobs": 2.5"#,
        r#""n_probs": 21"#,
        r#""n_probs": [1]"#,
        r#""logprobs": 21"#,
        r#""logprobs": "true""#,
    ];
    let served = [
        r#""n": 1"#,
        r#""n_cmpl": 1"#,
        r#""logprobs": true, "top_logprobs": 20"#,
        r#""logprobs": false"#,
        r#""logprobs": 5"#,
        r#""n_probs": 0"#,
    ];
    for route in CHATS {
        checks(route, around, "field_out_of_range", &refused);
        checks(route, around, "", &served);
    }
}

#[test]
fn media_from_anywhere_but_inline_is_refused() {
    let chat = r#"{"model": "m", "messages": [{"role": "user", "content": [$]}]}"#;
    let responses = r#"{"model": "m", "input": [{"role": "user", "content": [$]}]}"#;
    let output = r#"{"model": "m", "input": [{"type": "function_call_output", "call_id": "1", "output": [$]}]}"#;
    let image = r#"{"type": "input_image", "image_url": "data:image/jpeg;base64,AA=="}"#;
    let served = [
        r#"{"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}}"#,
        r#"{"type": "input_audio", "input_audio": {"data": "AA==", "format": "wav"}}"#,
        r#"{"type": "input_audio", "input_audio": {"data": "data:audio/wav;base64,AA=="}}"#,
        r#"{"type": "video_url", "video_url": {"url": "data:video/mp4;base64,AA=="}}"#,
        r#"{"type": "text", "text": "https://example.com"}"#,
    ];
    checks(ChatCompletions, chat, "", &served);
    checks(Responses, responses, "", &[image]);
    checks(Responses, output, "", &[image]);
    let refused = [
        r#"{"type": "image_url", "image_url": {"url": "https://example.com/secret.png"}}"#,
        r#"{"type": "image_url", "image_url": {"url": "data:secret,AA=="}}"#,
        r#"{"type": "image_url", "image_url": {"url": "file:///secret"}}"#,
        r#"{"type": "input_audio", "input_audio": {"url": "http://example.com/secret.wav"}}"#,
        r#"{"type": "input_audio", "input_audio": {"data": 7, "url": "http://example.com/secret.wav"}}"#,
        r#"{"type": "input_video", "input_video": {"url": "https://example.com/secret.mp4"}}"#,
    ];
    checks(ChatCompletions, chat, "unsupported_input", &refused);
    let url = r#"{"type": "input_image", "image_url": "https://example.com/secret.png"}"#;
    let data = r#"{"type": "input_image", "image_url": "data:secret,AA=="}"#;
    checks(Responses, responses, "unsupported_input", &[url]);
    checks(Responses, output, "unsupported_input", &[data]);
    let extra = r#"{"model": "m", "input": "hi", "extra_params": {"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "https://example.com/secret.png"}}]}]}}"#;
    assert_eq!(check_refused(Responses, extra), "unsupported_input");
}

#[test]
fn a_response_format_of_a_type_llama_server_would_name_in_its_error_is_refused() {
    let chat = r#"{"model": "m", "messages": [], "response_format": $}"#;
    let top = r#"{"model": "m", "input": "hi", "response_format": $}"#;
    let extra = r#"{"model": "m", "input": "hi", "extra_params": {"response_format": $}}"#;
    let both = r#"{"model": "m", "input": "hi", "response_format": $, "extra_params": {"response_format": $}}"#;
    let served = [
        "null",
        r#"{"type": "text"}"#,
        r#"{"type": "json_object"}"#,
        r#"{"type": "json_schema", "json_schema": {"name": "a", "schema": {"type": "object"}}}"#,
    ];
    checks(ChatCompletions, chat, "", &served);
    checks(Responses, both, "", &served);
    let refused = [r#"{"type": "secret"}"#, r#""secret""#, r#"{"type": 7}"#];
    checks(ChatCompletions, chat, "invalid_body", &refused);
    // llama-server copies a Responses request's response_format on, and extra_params' over it.
    checks(Responses, top, "invalid_body", &refused);
    checks(Responses, extra, "invalid_body", &refused);
}

#[test]
fn a_tool_choice_among_many_tools_is_checked_in_time_linear_in_them() {
    // The most tools a request holds, and an allowed_tools choice of each: 100 million name
    // comparisons if each choice were checked against every tool.
    let tools: Vec<Value> = (0..MAX_ENTRIES)
        .map(|n| json!({"type": "function", "function": {"name": format!("f{n}")}}))
        .collect();
    let choice =
        json!({"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": tools}});
    let body = json!({"model": "m", "messages": [], "tools": tools, "tool_choice": choice});
    let (sent, checked) = std::sync::mpsc::channel();
    std::thread::spawn(move || _ = sent.send(check_refused(ChatCompletions, &body.to_string())));
    let code = checked.recv_timeout(std::time::Duration::from_secs(20));
    assert_eq!(code.expect("the check took longer than 20 s"), "");
}

#[test]
fn a_chat_tool_choice_naming_a_function_not_supplied_once_is_refused() {
    let f = r#"{"type": "function", "function": {"name": "f"}}"#;
    let g = r#"{"type": "function", "function": {"name": "g"}}"#;
    let around =
        format!(r#"{{"model": "m", "messages": [], "tools": [{f}, {g}], "tool_choice": $}}"#);
    let served = [
        r#""none""#,
        r#""required""#,
        f,
        r#"{"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [{"type": "function", "function": {"name": "f"}}]}}"#,
        r#"{"type": "allowed_tools", "allowed_tools": {"mode": "required", "tools": [{"type": "function", "function": {"name": "f"}}, {"type": "function", "function": {"name": "g"}}]}}"#,
    ];
    checks(ChatCompletions, &around, "", &served);
    // llama-server names a chosen tool the request doesn't supply exactly once in its error.
    let around = r#"{"model": "m", "messages": [], "tools": $, "tool_choice": {"type": "function", "function": {"name": "f"}}}"#;
    let twice = format!("[{f}, {f}]");
    checks(ChatCompletions, around, "invalid_body", &[&twice]);
    let around = r#"{"model": "m", "messages": [], "tools": null, "tool_choice": $}"#;
    let secret = r#"{"type": "function", "function": {"name": "secret"}}"#;
    checks(ChatCompletions, around, "invalid_body", &[secret]);
    let around = format!(r#"{{"model": "m", "messages": [], "tools": [{f}], "tool_choice": $}}"#);
    let refused = [
        secret,
        r#"{"type": "function", "function": {"name": ""}}"#,
        r#"{"type": "function", "function": {"name": 7}}"#,
        r#"{"type": "function", "name": "f"}"#,
        r#"{"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [{"type": "function", "function": {"name": "secret"}}]}}"#,
        r#"{"type": "allowed_tools", "allowed_tools": {"mode": "secret", "tools": [{"type": "function", "function": {"name": "f"}}]}}"#,
        r#"{"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [{"type": "secret", "function": {"name": "f"}}]}}"#,
        r#"{"type": "allowed_tools", "allowed_tools": {"mode": "auto"}}"#,
    ];
    checks(ChatCompletions, &around, "invalid_body", &refused);
}

#[test]
fn a_chat_request_llama_server_would_log_whole_as_it_refused_it_is_refused_first() {
    let messages = [
        r#"["secret"]"#,
        r#"[{"content": "secret"}]"#,
        r#"[{"role": 1, "content": "secret"}]"#,
        r#"[{"role": "user", "content": {"text": "secret"}}]"#,
        r#"[{"role": "user", "content": [{"text": "secret"}]}]"#,
        r#"[{"role": "assistant", "tool_calls": [{"function": {"name": "f", "arguments": "secret"}}]}]"#,
        r#"[{"role": "assistant", "tool_calls": [{"type": "code", "function": {"name": "f"}}]}]"#,
        r#"[{"role": "assistant", "tool_calls": [{"type": "function", "function": {"arguments": "secret"}}]}]"#,
        r#"[{"role": "assistant", "tool_calls": {"type": "function"}}]"#,
        r#"{"role": "user", "content": "secret"}"#,
    ];
    let tools = [
        r#"{"name": "secret"}"#,
        r#"[{"function": {"name": "f", "description": "secret"}}]"#,
        r#"[{"type": "custom", "function": {"name": "f", "description": "secret"}}]"#,
        r#"[{"type": "function", "function": {"description": "secret"}}]"#,
        r#"[{"type": "function", "function": {"name": "f", "description": null}}]"#,
        r#"[{"type": "function", "function": {"name": "f", "defer_loading": "secret"}}]"#,
        r#"[{"type": "function", "defer_loading": 1, "function": {"name": "f"}}]"#,
    ];
    let choices = [r#""secret""#, r#"{"type": "secret"}"#, "7"];
    let refused = "invalid_body";
    let (message, tool) = (
        r#"{"model": "m", "messages": $}"#,
        r#"{"model": "m", "messages": [], "tools": $}"#,
    );
    checks(ChatCompletions, message, refused, &messages);
    checks(ChatCompletions, tool, refused, &tools);
    let choice = r#"{"model": "m", "messages": [], "tool_choice": $}"#;
    checks(ChatCompletions, choice, refused, &choices);
    let fine = json!({
        "model": "m",
        "messages": [
            {"role": "system", "content": "Be brief."},
            {"role": "user", "content": [{"type": "text", "text": "hi"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}}]},
            {"role": "assistant", "content": null, "tool_calls": [{"id": "1", "type": "function", "function": {"name": "f", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "1", "content": "42"},
        ],
        "tools": [{"type": "function", "function": {"name": "f", "description": "d", "parameters": {"type": "object"}}}],
        "tool_choice": "auto",
    });
    assert_eq!(check_refused(ChatCompletions, &fine.to_string()), "");
    // Lemonade builds a Messages request's chat request anew, of a tool result's text.
    let anthropic = r#"{"model": "m", "max_tokens": 8, "messages": [{"role": "user", "content": [{"type": "tool_result", "content": "x"}]}]}"#;
    assert_eq!(check_refused(Messages, anthropic), "");
}
