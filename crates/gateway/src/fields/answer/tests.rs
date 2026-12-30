use serde_json::{Value, json};

use super::*;
use crate::fields::tests::*;

#[test]
fn an_answer_gives_back_the_model_as_the_client_named_it() {
    let answer = br#"{"model": "user.engine", "choices": [{"message": {"content": "42"}}]}"#;
    let given: Value = serde_json::from_str(
        &for_client(answer, "Qwen3-0.6B", &Namespaced::default())
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let want = json!({"model": "Qwen3-0.6B", "choices": [{"message": {"content": "42"}}]});
    assert_eq!(given, want);
    assert_eq!(
        for_client(b"data: not json", "m", &Namespaced::default()),
        Err(Unreadable)
    );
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
        let sent = for_client(event.as_bytes(), "Qwen3-0.6B", &Namespaced::default());
        assert_eq!(sent, Ok(Some(given.to_owned())), "{event}");
    }
    for event in [
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"model"}}"#,
        r#"{"type":"message_delta","message":"user.engine"}"#,
    ] {
        assert_eq!(
            for_client(event.as_bytes(), "Qwen3-0.6B", &Namespaced::default()),
            Ok(None),
            "{event}"
        );
    }
}

#[test]
fn no_answer_says_how_much_of_its_prompt_was_cached_or_how_long_it_took() {
    let progress = r#"{"total":2093,"cache":2092,"processed":2093,"time_ms":17}"#;
    let context = r#"{"last_prompt_tokens":2093,"evaluated_prompt_tokens":1,"cached_prompt_tokens":2092,"uncached_prompt_tokens":1,"slot_id":0,"retained_context_tokens":2096,"capacity_tokens":8192}"#;
    // Each answer's `$t` stands for llama-server's timings, `$p` for its prompt progress, and `$c`
    // for Lemonade's context counts, as it adds them to a chat completion's last chunk.
    for (answer, given) in [
        (
            r#"{"choices":[{"index":0,"message":{"role":"assistant","content":"hi"}}],"model":"user.engine","object":"chat.completion","usage":{"completion_tokens":3,"prompt_tokens":2093,"total_tokens":2096,"prompt_tokens_details":{"cached_tokens":2092}},"timings":$t}"#,
            r#"{"choices":[{"index":0,"message":{"role":"assistant","content":"hi"}}],"model":"Qwen3-0.6B","object":"chat.completion","usage":{"completion_tokens":3,"prompt_tokens":2093,"total_tokens":2096}}"#,
        ),
        (
            r#"{"choices":[{"index":0,"delta":{"content":"h"}}],"model":"user.engine","object":"chat.completion.chunk","timings":$t,"prompt_progress":$p}"#,
            r#"{"choices":[{"index":0,"delta":{"content":"h"}}],"model":"Qwen3-0.6B","object":"chat.completion.chunk"}"#,
        ),
        (
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"model":"user.engine","object":"chat.completion.chunk","timings":$t,"x_lemonade_context":$c}"#,
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"model":"Qwen3-0.6B","object":"chat.completion.chunk"}"#,
        ),
        (
            r#"{"id":"resp_1","model":"user.engine","object":"response","output":[],"status":"completed","usage":{"input_tokens":2093,"output_tokens":3,"total_tokens":2096,"input_tokens_details":{"cached_tokens":2092}}}"#,
            r#"{"id":"resp_1","model":"Qwen3-0.6B","object":"response","output":[],"status":"completed","usage":{"input_tokens":2093,"output_tokens":3,"total_tokens":2096}}"#,
        ),
        (
            r#"{"type":"response.completed","response":{"id":"resp_1","object":"response","status":"completed","model":"user.engine","output":[],"usage":{"input_tokens":2093,"output_tokens":3,"total_tokens":2096,"input_tokens_details":{"cached_tokens":2092}}},"timings":$t}"#,
            r#"{"type":"response.completed","response":{"id":"resp_1","object":"response","status":"completed","model":"Qwen3-0.6B","output":[],"usage":{"input_tokens":2093,"output_tokens":3,"total_tokens":2096}}}"#,
        ),
        (
            r#"{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"user.engine","stop_reason":"end_turn","usage":{"cache_read_input_tokens":2092,"input_tokens":1,"output_tokens":3},"timings":$t}"#,
            r#"{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"Qwen3-0.6B","stop_reason":"end_turn","usage":{"input_tokens":2093,"output_tokens":3}}"#,
        ),
        (
            r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"user.engine","usage":{"cache_read_input_tokens":2092,"input_tokens":1,"output_tokens":0}}}"#,
            r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"Qwen3-0.6B","usage":{"input_tokens":2093,"output_tokens":0}}}"#,
        ),
        (
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3},"timings":$t}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}"#,
        ),
    ] {
        let answer = answer
            .replace("$t", TIMINGS)
            .replace("$p", progress)
            .replace("$c", context);
        let sent = for_client(answer.as_bytes(), "Qwen3-0.6B", &Namespaced::default()).unwrap();
        assert_eq!(sent.as_deref(), Some(given), "{answer}");
    }
    let text = r#"{"choices":[{"delta":{"content":"\"timings\": {\"cache_n\": 1}"}}]}"#;
    assert_eq!(
        for_client(text.as_bytes(), "m", &Namespaced::default()),
        Ok(None),
        "content stays as it came"
    );
    for unread in [
        r#"{"model":"user.engine","choices":[],"timings":$t,"timings":{}}"#,
        r#"{"model":"user.engine","usage":{"prompt_tokens":3,"prompt_tokens_details":{"cached_tokens":2},"prompt_tokens":3}}"#,
        r#"{"type":"message_start","message":{"model":"x","model":"y","usage":{"cache_read_input_tokens":2}}}"#,
        r#"[{"timings":$t}]"#,
    ] {
        let unread = unread.replace("$t", TIMINGS);
        assert_eq!(
            for_client(unread.as_bytes(), "m", &Namespaced::default()),
            Err(Unreadable),
            "{unread}"
        );
    }
}

#[test]
fn an_engine_error_is_read_by_its_kind_in_each_apis_shape_and_nothing_else_is_one() {
    for (kind, event) in [
        (
            "unavailable_error",
            r#"{"error":{"code":503,"message":"server is shutting down","type":"unavailable_error"}}"#,
        ),
        (
            "api_error",
            r#"{"error":{"message":"llama-server was unresponsive","type":"api_error"},"type":"error"}"#,
        ),
        (
            "server_error",
            r#"{"type":"error","code":"server_error","message":"failed"}"#,
        ),
        (
            "server_error",
            r#"{"type":"response.failed","response":{"error":{"code":"server_error"}}}"#,
        ),
        ("unknown", r#"{"error":{"message":"no kind"}}"#),
    ] {
        assert_eq!(engine_error(event.as_bytes()).as_deref(), Some(kind), "{event}");
    }
    for event in [
        r#"{"type":"response.completed","response":{"error":null}}"#,
        r#"{"error":null}"#,
        r#"{"choices":[{"delta":{"content":"\"error\""}}]}"#,
        "[DONE]",
    ] {
        assert_eq!(engine_error(event.as_bytes()), None, "{event}");
    }
}

#[test]
fn only_an_event_with_generated_output_carries_it() {
    for event in [
        r#"{"choices":[{"index":0,"delta":{"content":"The"}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"reasoning_content":"Hm"}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"name":"ls"}}]}}]}"#,
        r#"{"type":"response.output_text.delta","delta":"The"}"#,
        r#"{"type":"response.function_call_arguments.delta","delta":"{"}"#,
        r#"{"type":"response.output_item.added","item":{"type":"function_call","name":"ls"}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{"}}"#,
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"ls","input":{}}}"#,
    ] {
        assert!(carries_output(event.as_bytes()), "{event}");
    }
    for event in [
        r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":null}}]}"#,
        r#"{"choices":[{"index":0,"delta":{"content":""}}]}"#,
        r#"{"type":"response.output_text.delta","delta":""}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":""}}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":5}}"#,
        r#"{"type":"response.created","response":{"output":[]}}"#,
        r#"{"type":"response.output_item.added","item":{"type":"message","content":[]}}"#,
        r#"{"type":"message_start","message":{"content":[]}}"#,
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
        r#"{"type":"ping"}"#,
        "[DONE]",
    ] {
        assert!(!carries_output(event.as_bytes()), "{event}");
    }
}

/// The names a Codex request gave its MCP server's tool, as the gateway checked it.
pub(crate) fn codex_namespaced() -> Namespaced {
    let body = r#"{"model": "m", "input": "hi", "tools": [{"type": "namespace", "name": "mcp__l8s", "tools": [{"type": "function", "name": "run_code"}]}]}"#;
    crate::fields::check(crate::fields::Route::Responses, body.as_bytes())
        .unwrap()
        .namespaced
}

#[test]
fn a_call_of_a_namespaces_function_goes_back_named_as_the_client_named_it() {
    let call = |name: &str| {
        format!(
            r#"{{"type":"function_call","id":"fc_1","call_id":"c1","name":"{name}","arguments":"{{}}","status":"completed"}}"#
        )
    };
    let flat = call("mcp__l8s__run_code");
    let back = json!({"type": "function_call", "id": "fc_1", "call_id": "c1", "name": "run_code", "arguments": "{}", "status": "completed", "namespace": "mcp__l8s"});
    let other = call("shell");
    for (answer, want) in [
        (
            format!(r#"{{"id":"resp_1","object":"response","model":"user.engine","output":[{flat},{other}]}}"#),
            json!({"id": "resp_1", "object": "response", "model": "Qwen3-0.6B", "output": [back, serde_json::from_str::<Value>(&other).unwrap()]}),
        ),
        (
            format!(r#"{{"type":"response.output_item.added","output_index":0,"item":{flat}}}"#),
            json!({"type": "response.output_item.added", "output_index": 0, "item": back}),
        ),
        (
            format!(r#"{{"type":"response.output_item.done","output_index":0,"item":{flat}}}"#),
            json!({"type": "response.output_item.done", "output_index": 0, "item": back}),
        ),
        (
            format!(
                r#"{{"type":"response.completed","response":{{"id":"resp_1","model":"user.engine","output":[{flat}]}}}}"#
            ),
            json!({"type": "response.completed", "response": {"id": "resp_1", "model": "Qwen3-0.6B", "output": [back]}}),
        ),
    ] {
        let given = for_client(answer.as_bytes(), "Qwen3-0.6B", &codex_namespaced());
        let given: Value = serde_json::from_str(&given.unwrap().unwrap()).unwrap();
        assert_eq!(given, want, "{answer}");
    }
    let event = format!(r#"{{"type":"response.output_item.done","item":{other}}}"#);
    assert_eq!(for_client(event.as_bytes(), "m", &codex_namespaced()), Ok(None));
}

#[test]
fn a_call_of_a_namespaces_function_that_cant_be_read_to_name_back_is_unreadable() {
    // A field twice in the call, as the fuzz target found.
    let call = r#"{"type":"function_call","id":"fc_1","created":1,"created":1,"call_id":"c1","name":"mcp__l8s__run_code","arguments":"{}"}"#;
    // The name twice, in response.completed, as CI's fuzz run found.
    let named_twice = r#"{"type":"function_call","id":"fc_1","call_id":"c1","name":"mcp__l8s__run_code","a_id":"c1","name":"mcp__l8s__run_code","arguments":"{}"}"#;
    for answer in [
        format!(r#"{{"id":"resp_1","object":"response","output":[{call}]}}"#),
        format!(r#"{{"type":"response.output_item.done","item":{call}}}"#),
        format!(r#"{{"type":"response.completed","response":{{"model":"Qwen3-0.6B","output":[{named_twice}]}}}}"#),
    ] {
        assert_eq!(
            for_client(answer.as_bytes(), "m", &codex_namespaced()),
            Err(Unreadable),
            "{answer}"
        );
    }
}

#[test]
fn an_answer_says_what_its_engines_cache_served_in_llama_servers_timings_lemonades_context_or_its_usage() {
    let context = r#"{"cached_prompt_tokens":1500,"uncached_prompt_tokens":593}"#;
    for (answer, said) in [
        (format!(r#"{{"choices":[],"timings":{TIMINGS}}}"#), Some((2092, 2093))),
        (
            format!(r#"{{"choices":[],"x_lemonade_context":{context}}}"#),
            Some((1500, 2093)),
        ),
        (
            format!(r#"{{"timings":{TIMINGS},"x_lemonade_context":{context}}}"#),
            Some((2092, 2093)),
        ),
        (
            r#"{"choices":[{"delta":{"content":"\"cache_n\": 1"}}]}"#.to_owned(),
            None,
        ),
        (
            r#"{"usage":{"prompt_tokens":2093,"prompt_tokens_details":{"cached_tokens":2092}}}"#.to_owned(),
            Some((2092, 2093)),
        ),
        (
            r#"{"type":"response.completed","response":{"usage":{"input_tokens":2093,"input_tokens_details":{"cached_tokens":2092}}}}"#.to_owned(),
            Some((2092, 2093)),
        ),
        (
            r#"{"type":"message_start","message":{"usage":{"input_tokens":1,"cache_read_input_tokens":2000,"cache_creation_input_tokens":92}}}"#.to_owned(),
            Some((2000, 2093)),
        ),
        (
            r#"{"type":"error","message":"no","timings":{"cache_n":1,"prompt_n":2}}"#.to_owned(),
            Some((1, 3)),
        ),
        (r#"{"usage":{"prompt_tokens":2093,"completion_tokens":3}}"#.to_owned(), None),
        (
            r#"{"usage":{"prompt_tokens":2093,"prompt_tokens_details":{"cached_tokens":2093}}}"#.to_owned(),
            Some((2093, 2093)),
        ),
        (
            r#"{"usage":{"prompt_tokens":2093,"prompt_tokens_details":{"cached_tokens":2094}}}"#.to_owned(),
            None,
        ),
        (
            r#"{"timings":{"cache_n":"x"},"usage":{"input_tokens":5,"cache_read_input_tokens":2}}"#.to_owned(),
            Some((2, 7)),
        ),
        (r#"{"timings":{"cache_n":5}}"#.to_owned(), None),
        (r#"{"choices":[]}"#.to_owned(), None),
    ] {
        let said = said.map(|(cached, prompt)| PromptCache { cached, prompt });
        assert_eq!(prompt_cache(answer.as_bytes()), said, "{answer}");
    }
}
