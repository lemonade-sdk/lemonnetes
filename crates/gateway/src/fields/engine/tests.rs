use serde_json::json;

use crate::fields::tests::for_the_engine;

use super::*;
use crate::fields::Route::*;
use crate::fields::tests::*;

#[test]
fn a_reasoning_effort_turns_an_optional_models_thinking_on_with_its_cards_sampling() {
    let chat = json!({"model": "m", "messages": [], "reasoning_effort": "high", "top_p": 0.9});
    let want = json!({
        "model": "user.engine",
        "messages": [],
        "reasoning_effort": "high",
        "top_p": 0.9,
        "chat_template_kwargs": {"enable_thinking": true},
        "temperature": 1.0,
        "presence_penalty": 1.5,
    });
    assert_eq!(sent_switching(ChatCompletions, &chat), want);
    let responses = json!({"model": "m", "input": "hi", "reasoning": {"effort": "low"}});
    let sent = sent_switching(Responses, &responses);
    assert_eq!(
        sent["chat_template_kwargs"],
        json!({"enable_thinking": true})
    );
    assert_eq!(sent["temperature"], 1.0);
}

#[test]
fn an_effort_of_none_or_minimal_turns_thinking_off_with_the_cards_other_sampling() {
    let off = json!({"enable_thinking": false});
    for effort in ["none", "minimal"] {
        let chat = json!({"model": "m", "messages": [], "reasoning_effort": effort});
        let sent = sent_switching(ChatCompletions, &chat);
        assert_eq!(sent["chat_template_kwargs"], off, "{effort}");
        assert_eq!(sent["temperature"], 0.7, "{effort}");
        assert_eq!(sent["top_p"], 0.8, "{effort}");
        let responses = json!({"model": "m", "input": "hi", "reasoning": {"effort": effort}});
        let sent = sent_switching(Responses, &responses);
        assert_eq!(sent["chat_template_kwargs"], off, "{effort}");
        let listed = json!({"model": "m", "input": "hi", "reasoning": [effort]});
        let sent = sent_switching(Responses, &listed);
        assert!(sent.get("temperature").is_none(), "{sent}");
    }
}

#[test]
fn a_requests_own_enable_thinking_picks_the_mode_over_its_effort_and_gets_that_modes_sampling() {
    for (own, want) in [
        (
            json!({"model": "m", "messages": [], "reasoning_effort": "high", "chat_template_kwargs": {"enable_thinking": false}}),
            json!({"model": "user.engine", "messages": [], "reasoning_effort": "high", "chat_template_kwargs": {"enable_thinking": false}, "temperature": 0.7, "top_p": 0.8, "presence_penalty": 1.5}),
        ),
        (
            json!({"model": "m", "messages": [], "top_p": 0.9, "chat_template_kwargs": {"enable_thinking": true}}),
            json!({"model": "user.engine", "messages": [], "top_p": 0.9, "chat_template_kwargs": {"enable_thinking": true}, "temperature": 1.0, "presence_penalty": 1.5}),
        ),
    ] {
        assert_eq!(sent_switching(ChatCompletions, &own), want, "{own}");
    }
}

#[test]
fn the_mode_is_the_one_lemonade_and_llama_server_will_use_and_gets_that_modes_sampling() {
    // Lemonade turns thinking off for a chat request's own enable_thinking or thinking of false,
    // whatever its effort, and llama-server for an effort of none or off, whatever its template switch.
    let off = |route: Route, body: &str| {
        let sent = sent_switching(route, &serde_json::from_str(body).unwrap());
        assert_eq!(sent["temperature"], 0.7, "{body}: {sent}");
        assert_eq!(sent["top_p"], 0.8, "{body}: {sent}");
    };
    for chat in [
        r#"{"model": "m", "messages": [], "enable_thinking": false, "reasoning_effort": "high"}"#,
        r#"{"model": "m", "messages": [], "thinking": false, "reasoning_effort": "high"}"#,
        r#"{"model": "m", "messages": [], "thinking": {"type": "disabled"}, "reasoning_effort": "high"}"#,
        r#"{"model": "m", "messages": [], "reasoning_effort": "none", "chat_template_kwargs": {"enable_thinking": true}}"#,
        r#"{"model": "m", "messages": [], "reasoning_effort": "off", "chat_template_kwargs": {"enable_thinking": true}}"#,
    ] {
        off(ChatCompletions, chat);
    }
    off(
        Responses,
        r#"{"model": "m", "input": "hi", "reasoning": {"effort": "none"}, "chat_template_kwargs": {"enable_thinking": true}}"#,
    );
    // Lemonade takes enable_thinking over thinking, and turns nothing on for either.
    let on = json!({"model": "m", "messages": [], "enable_thinking": true, "thinking": false, "reasoning_effort": "high"});
    assert_eq!(sent_switching(ChatCompletions, &on)["temperature"], 1.0);
}

#[test]
fn requests_that_ask_for_no_mode_and_other_models_go_on_as_they_came() {
    let plain = json!({"model": "m", "messages": [], "reasoning_effort": "high"});
    assert_eq!(sent(ChatCompletions, &plain), for_the_engine(&plain));
    let unasked = json!({"model": "m", "messages": []});
    assert_eq!(
        sent_switching(ChatCompletions, &unasked),
        for_the_engine(&unasked)
    );
    for messages in [
        json!({"model": "m", "messages": [], "max_tokens": 8, "thinking": {"type": "enabled", "budget_tokens": 1024}}),
        // Lemonade drops a Messages request's chat template arguments, so its engine's own mode stands.
        json!({"model": "m", "messages": [], "max_tokens": 8, "chat_template_kwargs": {"enable_thinking": true}}),
    ] {
        let want = for_the_engine(&messages);
        assert_eq!(sent_switching(Messages, &messages), want, "{messages}");
    }
}

#[test]
fn a_responses_body_of_the_most_fields_takes_its_cards_sampling_after_store_is_added() {
    let mut body = json!({"model": "m", "reasoning": {"effort": "high"}});
    for i in 2..MAX_FIELDS {
        body[format!("f{i}")] = json!(0);
    }
    let sent = sent_switching(Responses, &body);
    assert_eq!(sent.as_object().unwrap().len(), MAX_FIELDS + 5);
    assert_eq!(sent["store"], false);
    assert_eq!(sent["temperature"], 1.0);
}
