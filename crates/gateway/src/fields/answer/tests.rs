use serde_json::{Value, json};

use super::*;
use crate::harness::*;

#[test]
fn an_answer_gives_back_the_model_as_the_client_named_it() {
    let answer = br#"{"model": "user.engine", "choices": [{"message": {"content": "42"}}]}"#;
    let given: Value =
        serde_json::from_str(&for_client(answer, "Qwen3-0.6B").unwrap().unwrap()).unwrap();
    assert_eq!(
        given,
        json!({"model": "Qwen3-0.6B", "choices": [{"message": {"content": "42"}}]})
    );
    assert_eq!(for_client(b"data: not json", "m"), Err(Unreadable));
}

#[test]
fn each_streamed_event_names_only_the_model_the_client_asked_for_and_is_otherwise_as_it_came() {
    for (event, given) in [
        (
            r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"/var/lib/lemonade/.cache/huggingface/hub/models--unsloth--Qwen3-0.6B-GGUF/snapshots/1/Qwen3-0.6B-Q4_0.gguf","system_fingerprint":"b1-abc","choices":[{"index":0,"delta":{"content":"4"}}]}"#,
            r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"Qwen3-0.6B","system_fingerprint":"b1-abc","choices":[{"index":0,"delta":{"content":"4"}}]}"#,
        ),
        (
            r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"user.engine-finance","content":[],"usage":{"input_tokens":0}}}"#,
            r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"Qwen3-0.6B","content":[],"usage":{"input_tokens":0}}}"#,
        ),
        (
            r#"{"type":"response.completed","sequence_number":9,"response":{"id":"resp_1","object":"response","model":"user.engine-finance","output":[{"type":"message","content":[{"type":"output_text","text":"\"model\": 42"}]}]}}"#,
            r#"{"type":"response.completed","sequence_number":9,"response":{"id":"resp_1","object":"response","model":"Qwen3-0.6B","output":[{"type":"message","content":[{"type":"output_text","text":"\"model\": 42"}]}]}}"#,
        ),
        // Only the carried object is the answer's: what it carries in turn goes on as it came.
        (
            r#"{"type":"message_start","message":{"model":"user.engine-finance","message":{"model":"user.engine-finance"}}}"#,
            r#"{"type":"message_start","message":{"model":"Qwen3-0.6B","message":{"model":"user.engine-finance"}}}"#,
        ),
    ] {
        assert_eq!(
            for_client(event.as_bytes(), "Qwen3-0.6B"),
            Ok(Some(given.to_owned()))
        );
    }
    for event in [
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"model"}}"#,
        r#"{"type":"message_delta","message":"user.engine"}"#,
    ] {
        assert_eq!(
            for_client(event.as_bytes(), "Qwen3-0.6B"),
            Ok(None),
            "{event}"
        );
    }
}

#[test]
fn no_answer_says_how_much_of_its_prompt_was_cached_or_how_long_it_took() {
    let progress = r#"{"total":2093,"cache":2092,"processed":2093,"time_ms":17}"#;
    for (shape, answer, given) in [
        (
            "chat completions",
            format!(
                r#"{{"choices":[{{"index":0,"message":{{"role":"assistant","content":"hi"}}}}],"model":"user.engine","object":"chat.completion","usage":{{"completion_tokens":3,"prompt_tokens":2093,"total_tokens":2096,"prompt_tokens_details":{{"cached_tokens":2092}}}},"timings":{TIMINGS}}}"#
            ),
            r#"{"choices":[{"index":0,"message":{"role":"assistant","content":"hi"}}],"model":"Qwen3-0.6B","object":"chat.completion","usage":{"completion_tokens":3,"prompt_tokens":2093,"total_tokens":2096}}"#,
        ),
        (
            "a chat completions chunk with progress",
            format!(
                r#"{{"choices":[{{"index":0,"delta":{{"content":"h"}}}}],"model":"user.engine","object":"chat.completion.chunk","timings":{TIMINGS},"prompt_progress":{progress}}}"#
            ),
            r#"{"choices":[{"index":0,"delta":{"content":"h"}}],"model":"Qwen3-0.6B","object":"chat.completion.chunk"}"#,
        ),
        (
            "the Responses API",
            r#"{"id":"resp_1","model":"user.engine","object":"response","output":[],"status":"completed","usage":{"input_tokens":2093,"output_tokens":3,"total_tokens":2096,"input_tokens_details":{"cached_tokens":2092}}}"#.to_owned(),
            r#"{"id":"resp_1","model":"Qwen3-0.6B","object":"response","output":[],"status":"completed","usage":{"input_tokens":2093,"output_tokens":3,"total_tokens":2096}}"#,
        ),
        (
            "the Responses API's last event",
            format!(
                r#"{{"type":"response.completed","response":{{"id":"resp_1","object":"response","status":"completed","model":"user.engine","output":[],"usage":{{"input_tokens":2093,"output_tokens":3,"total_tokens":2096,"input_tokens_details":{{"cached_tokens":2092}}}}}},"timings":{TIMINGS}}}"#
            ),
            r#"{"type":"response.completed","response":{"id":"resp_1","object":"response","status":"completed","model":"Qwen3-0.6B","output":[],"usage":{"input_tokens":2093,"output_tokens":3,"total_tokens":2096}}}"#,
        ),
        (
            "the Messages API",
            format!(
                r#"{{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"user.engine","stop_reason":"end_turn","usage":{{"cache_read_input_tokens":2092,"input_tokens":1,"output_tokens":3}},"timings":{TIMINGS}}}"#
            ),
            r#"{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"Qwen3-0.6B","stop_reason":"end_turn","usage":{"input_tokens":2093,"output_tokens":3}}"#,
        ),
        (
            "the Messages API's first event",
            r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"user.engine","usage":{"cache_read_input_tokens":2092,"input_tokens":1,"output_tokens":0}}}"#.to_owned(),
            r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"Qwen3-0.6B","usage":{"input_tokens":2093,"output_tokens":0}}}"#,
        ),
        (
            "the Messages API's last delta",
            format!(
                r#"{{"type":"message_delta","delta":{{"stop_reason":"end_turn"}},"usage":{{"output_tokens":3}},"timings":{TIMINGS}}}"#
            ),
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}"#,
        ),
    ] {
        assert_eq!(
            for_client(answer.as_bytes(), "Qwen3-0.6B")
                .unwrap()
                .as_deref(),
            Some(given),
            "{shape}"
        );
    }
    let text = r#"{"choices":[{"delta":{"content":"\"timings\": {\"cache_n\": 1}"}}]}"#;
    assert_eq!(
        for_client(text.as_bytes(), "m"),
        Ok(None),
        "content stays as it came"
    );
    for unread in [
        format!(r#"{{"model":"user.engine","choices":[],"timings":{TIMINGS},"timings":{{}}}}"#),
        r#"{"model":"user.engine","usage":{"prompt_tokens":3,"prompt_tokens_details":{"cached_tokens":2},"prompt_tokens":3}}"#
            .to_owned(),
        r#"{"type":"message_start","message":{"model":"x","model":"y","usage":{"cache_read_input_tokens":2}}}"#
            .to_owned(),
        format!(r#"[{{"timings":{TIMINGS}}}]"#),
    ] {
        assert_eq!(
            for_client(unread.as_bytes(), "m"),
            Err(Unreadable),
            "{unread}"
        );
    }
}

#[test]
fn an_engine_error_is_read_by_its_kind_in_each_apis_shape_and_nothing_else_is_one() {
    for (event, kind) in [
        (
            r#"{"error":{"code":503,"message":"server is shutting down","type":"unavailable_error"}}"#,
            Some("unavailable_error"),
        ),
        (
            r#"{"error":{"message":"llama-server was unresponsive","type":"api_error"},"type":"error"}"#,
            Some("api_error"),
        ),
        (
            r#"{"type":"error","code":"server_error","message":"failed"}"#,
            Some("server_error"),
        ),
        (
            r#"{"type":"response.failed","response":{"error":{"code":"server_error"}}}"#,
            Some("server_error"),
        ),
        (r#"{"error":{"message":"no kind"}}"#, Some("unknown")),
        (
            r#"{"type":"response.completed","response":{"error":null}}"#,
            None,
        ),
        (r#"{"error":null}"#, None),
        (r#"{"choices":[{"delta":{"content":"\"error\""}}]}"#, None),
        ("[DONE]", None),
    ] {
        assert_eq!(
            super::engine_error(event.as_bytes()).as_deref(),
            kind,
            "{event}"
        );
    }
}

#[test]
fn only_an_event_with_generated_output_carries_it() {
    for (event, output) in [
        (
            r#"{"choices":[{"index":0,"delta":{"content":"The"}}]}"#,
            true,
        ),
        (
            r#"{"choices":[{"index":0,"delta":{"reasoning_content":"Hm"}}]}"#,
            true,
        ),
        (
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"name":"ls"}}]}}]}"#,
            true,
        ),
        (
            r#"{"type":"response.output_text.delta","delta":"The"}"#,
            true,
        ),
        (
            r#"{"type":"response.function_call_arguments.delta","delta":"{"}"#,
            true,
        ),
        (
            r#"{"type":"response.output_item.added","item":{"type":"function_call","name":"ls"}}"#,
            true,
        ),
        (
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{"}}"#,
            true,
        ),
        (
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"ls","input":{}}}"#,
            true,
        ),
        (
            r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":null}}]}"#,
            false,
        ),
        (r#"{"choices":[{"index":0,"delta":{"content":""}}]}"#, false),
        (r#"{"type":"response.output_text.delta","delta":""}"#, false),
        (
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":""}}"#,
            false,
        ),
        (r#"{"choices":[],"usage":{"prompt_tokens":5}}"#, false),
        (
            r#"{"type":"response.created","response":{"output":[]}}"#,
            false,
        ),
        (
            r#"{"type":"response.output_item.added","item":{"type":"message","content":[]}}"#,
            false,
        ),
        (
            r#"{"type":"message_start","message":{"content":[]}}"#,
            false,
        ),
        (
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            false,
        ),
        (r#"{"type":"ping"}"#, false),
        ("[DONE]", false),
    ] {
        assert_eq!(carries_output(event.as_bytes()), output, "{event}");
    }
}
