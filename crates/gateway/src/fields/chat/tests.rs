use serde_json::{Value, json};

use crate::fields::{MAX_ENTRIES, Route, check};

use crate::harness::*;

#[test]
fn chat_goes_to_the_engine_as_it_came_but_for_the_model() {
    let body = json!({"model": "Qwen3-0.6B", "messages": [], "temperature": 0});
    assert_eq!(
        check(Route::ChatCompletions, body.to_string().as_bytes())
            .unwrap()
            .model,
        "Qwen3-0.6B"
    );
    assert_eq!(
        sent(Route::ChatCompletions, &body),
        json!({"model": "user.engine", "messages": [], "temperature": 0})
    );
}

#[test]
fn a_cache_salt_and_n_discard_go_to_the_engine() {
    let body = json!({"model": "m", "messages": [], "cache_salt": "s", "n_discard": -1});
    let mut expected = body.clone();
    expected["model"] = json!("user.engine");
    assert_eq!(sent(Route::ChatCompletions, &body), expected);
}

#[test]
fn a_chat_request_asking_for_several_answers_or_many_alternatives_per_token_is_refused() {
    for route in [Route::ChatCompletions, Route::Responses, Route::Messages] {
        for field in [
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
        ] {
            let body = format!(r#"{{"model": "m", "messages": [], {field}}}"#);
            assert_eq!(check_refused(route, &body), "field_out_of_range", "{field}");
        }
        for field in [
            r#""n": 1"#,
            r#""n_cmpl": 1"#,
            r#""logprobs": true, "top_logprobs": 20"#,
            r#""logprobs": false"#,
            r#""logprobs": 5"#,
            r#""n_probs": 0"#,
        ] {
            let body = format!(r#"{{"model": "m", "messages": [], {field}}}"#);
            assert_eq!(check_refused(route, &body), "", "{field}");
        }
    }
}

#[test]
fn media_from_anywhere_but_inline_is_refused() {
    let chat =
        |part: Value| json!({"model": "m", "messages": [{"role": "user", "content": [part]}]});
    let responses =
        |part: Value| json!({"model": "m", "input": [{"role": "user", "content": [part]}]});
    let output = |part: Value| json!({"model": "m", "input": [{"type": "function_call_output", "call_id": "1", "output": [part]}]});
    for fine in [
        chat(json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}})),
        chat(json!({"type": "input_audio", "input_audio": {"data": "AA==", "format": "wav"}})),
        chat(json!({"type": "input_audio", "input_audio": {"data": "data:audio/wav;base64,AA=="}})),
        chat(json!({"type": "video_url", "video_url": {"url": "data:video/mp4;base64,AA=="}})),
        chat(json!({"type": "text", "text": "https://example.com"})),
        responses(json!({"type": "input_image", "image_url": "data:image/jpeg;base64,AA=="})),
        output(json!({"type": "input_image", "image_url": "data:image/jpeg;base64,AA=="})),
    ] {
        let route = if fine["messages"].is_null() {
            Route::Responses
        } else {
            Route::ChatCompletions
        };
        assert_eq!(check_refused(route, &fine.to_string()), "", "{fine}");
    }
    for (route, body) in [
        (
            Route::ChatCompletions,
            chat(
                json!({"type": "image_url", "image_url": {"url": "https://example.com/secret.png"}}),
            ),
        ),
        (
            Route::ChatCompletions,
            chat(json!({"type": "image_url", "image_url": {"url": "data:secret,AA=="}})),
        ),
        (
            Route::ChatCompletions,
            chat(json!({"type": "image_url", "image_url": {"url": "file:///secret"}})),
        ),
        (
            Route::ChatCompletions,
            chat(
                json!({"type": "input_audio", "input_audio": {"url": "http://example.com/secret.wav"}}),
            ),
        ),
        (
            Route::ChatCompletions,
            chat(
                json!({"type": "input_audio", "input_audio": {"data": 7, "url": "http://example.com/secret.wav"}}),
            ),
        ),
        (
            Route::ChatCompletions,
            chat(
                json!({"type": "input_video", "input_video": {"url": "https://example.com/secret.mp4"}}),
            ),
        ),
        (
            Route::Responses,
            responses(
                json!({"type": "input_image", "image_url": "https://example.com/secret.png"}),
            ),
        ),
        (
            Route::Responses,
            output(json!({"type": "input_image", "image_url": "data:secret,AA=="})),
        ),
        (
            Route::Responses,
            json!({"model": "m", "input": "hi", "extra_params": {"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "https://example.com/secret.png"}}]}]}}),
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
fn a_response_format_of_a_type_llama_server_would_name_in_its_error_is_refused() {
    for format in [
        json!(null),
        json!({"type": "text"}),
        json!({"type": "json_object"}),
        json!({"type": "json_schema", "json_schema": {"name": "a", "schema": {"type": "object"}}}),
    ] {
        let chat = json!({"model": "m", "messages": [], "response_format": format});
        assert_eq!(
            check_refused(Route::ChatCompletions, &chat.to_string()),
            "",
            "{chat}"
        );
        let responses = json!({"model": "m", "input": "hi", "response_format": format, "extra_params": {"response_format": format}});
        assert_eq!(
            check_refused(Route::Responses, &responses.to_string()),
            "",
            "{responses}"
        );
    }
    for format in [
        json!({"type": "secret"}),
        json!("secret"),
        json!({"type": 7}),
    ] {
        let chat = json!({"model": "m", "messages": [], "response_format": format});
        assert_eq!(
            check_refused(Route::ChatCompletions, &chat.to_string()),
            "invalid_body",
            "{chat}"
        );
        // llama-server copies a Responses request's response_format on, and extra_params' over it.
        for responses in [
            json!({"model": "m", "input": "hi", "response_format": format}),
            json!({"model": "m", "input": "hi", "extra_params": {"response_format": format}}),
        ] {
            assert_eq!(
                check_refused(Route::Responses, &responses.to_string()),
                "invalid_body",
                "{responses}"
            );
        }
    }
}

#[test]
fn a_tool_choice_among_many_tools_is_checked_in_time_linear_in_them() {
    // The most tools a request holds, and an allowed_tools choice of each: 100 million name
    // comparisons if each choice were checked against every tool.
    let count = MAX_ENTRIES;
    let tools: Vec<Value> = (0..count)
        .map(|n| json!({"type": "function", "function": {"name": format!("f{n}")}}))
        .collect();
    let body = json!({
        "model": "m",
        "messages": [],
        "tools": tools,
        "tool_choice": {"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": tools}},
    })
    .to_string();
    let (sent, checked) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        _ = sent.send(check_refused(Route::ChatCompletions, &body));
    });
    let code = checked
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the check took longer than 20 s");
    assert_eq!(code, "");
}

#[test]
fn a_chat_tool_choice_naming_a_function_not_supplied_once_is_refused() {
    let tool = |name: &str| json!({"type": "function", "function": {"name": name}});
    for choice in [
        json!("none"),
        json!("required"),
        json!({"type": "function", "function": {"name": "f"}}),
        json!({"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [{"type": "function", "function": {"name": "f"}}]}}),
        json!({"type": "allowed_tools", "allowed_tools": {"mode": "required", "tools": [{"type": "function", "function": {"name": "f"}}, {"type": "function", "function": {"name": "g"}}]}}),
    ] {
        let body = json!({"model": "m", "messages": [], "tools": [tool("f"), tool("g")], "tool_choice": choice});
        assert_eq!(
            check_refused(Route::ChatCompletions, &body.to_string()),
            "",
            "{body}"
        );
    }
    // llama-server names a chosen tool the request doesn't supply exactly once in its error.
    for (tools, choice) in [
        (
            json!(null),
            json!({"type": "function", "function": {"name": "secret"}}),
        ),
        (
            json!([tool("f")]),
            json!({"type": "function", "function": {"name": "secret"}}),
        ),
        (
            json!([tool("f"), tool("f")]),
            json!({"type": "function", "function": {"name": "f"}}),
        ),
        (
            json!([tool("f")]),
            json!({"type": "function", "function": {"name": ""}}),
        ),
        (
            json!([tool("f")]),
            json!({"type": "function", "function": {"name": 7}}),
        ),
        (json!([tool("f")]), json!({"type": "function", "name": "f"})),
        (
            json!([tool("f")]),
            json!({"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [{"type": "function", "function": {"name": "secret"}}]}}),
        ),
        (
            json!([tool("f")]),
            json!({"type": "allowed_tools", "allowed_tools": {"mode": "secret", "tools": [{"type": "function", "function": {"name": "f"}}]}}),
        ),
        (
            json!([tool("f")]),
            json!({"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": [{"type": "secret", "function": {"name": "f"}}]}}),
        ),
        (
            json!([tool("f")]),
            json!({"type": "allowed_tools", "allowed_tools": {"mode": "auto"}}),
        ),
    ] {
        let body = json!({"model": "m", "messages": [], "tools": tools, "tool_choice": choice});
        assert_eq!(
            check_refused(Route::ChatCompletions, &body.to_string()),
            "invalid_body",
            "{body}"
        );
    }
}

#[test]
fn a_chat_request_llama_server_would_log_whole_as_it_refused_it_is_refused_first() {
    for (field, value) in [
        ("messages", r#"["secret"]"#),
        ("messages", r#"[{"content": "secret"}]"#),
        ("messages", r#"[{"role": 1, "content": "secret"}]"#),
        (
            "messages",
            r#"[{"role": "user", "content": {"text": "secret"}}]"#,
        ),
        (
            "messages",
            r#"[{"role": "user", "content": [{"text": "secret"}]}]"#,
        ),
        (
            "messages",
            r#"[{"role": "assistant", "tool_calls": [{"function": {"name": "f", "arguments": "secret"}}]}]"#,
        ),
        (
            "messages",
            r#"[{"role": "assistant", "tool_calls": [{"type": "code", "function": {"name": "f"}}]}]"#,
        ),
        (
            "messages",
            r#"[{"role": "assistant", "tool_calls": [{"type": "function", "function": {"arguments": "secret"}}]}]"#,
        ),
        (
            "messages",
            r#"[{"role": "assistant", "tool_calls": {"type": "function"}}]"#,
        ),
        ("messages", r#"{"role": "user", "content": "secret"}"#),
        ("tools", r#"{"name": "secret"}"#),
        (
            "tools",
            r#"[{"function": {"name": "f", "description": "secret"}}]"#,
        ),
        (
            "tools",
            r#"[{"type": "custom", "function": {"name": "f", "description": "secret"}}]"#,
        ),
        (
            "tools",
            r#"[{"type": "function", "function": {"description": "secret"}}]"#,
        ),
        (
            "tools",
            r#"[{"type": "function", "function": {"name": "f", "description": null}}]"#,
        ),
        (
            "tools",
            r#"[{"type": "function", "function": {"name": "f", "defer_loading": "secret"}}]"#,
        ),
        (
            "tools",
            r#"[{"type": "function", "defer_loading": 1, "function": {"name": "f"}}]"#,
        ),
        ("tool_choice", r#""secret""#),
        ("tool_choice", r#"{"type": "secret"}"#),
        ("tool_choice", "7"),
    ] {
        let body = format!(r#"{{"model": "m", "messages": [], "{field}": {value}}}"#).replacen(
            r#""messages": [], "messages""#,
            r#""messages""#,
            1,
        );
        assert_eq!(
            check_refused(Route::ChatCompletions, &body),
            "invalid_body",
            "{body}"
        );
    }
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
    assert_eq!(check_refused(Route::ChatCompletions, &fine.to_string()), "");
    // Lemonade builds a Messages request's chat request anew, of a tool result's text.
    let anthropic = r#"{"model": "m", "max_tokens": 8, "messages": [{"role": "user", "content": [{"type": "tool_result", "content": "x"}]}]}"#;
    assert_eq!(check_refused(Route::Messages, anthropic), "");
}
