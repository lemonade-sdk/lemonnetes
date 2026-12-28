use serde_json::{Value, json};

use super::*;
use crate::harness::*;

#[test]
fn a_reasoning_effort_turns_an_optional_models_thinking_on_with_its_cards_sampling() {
    let chat = json!({"model": "m", "messages": [], "reasoning_effort": "high", "top_p": 0.9});
    assert_eq!(
        sent_switching(Route::ChatCompletions, &chat),
        json!({
            "model": "user.engine",
            "messages": [],
            "reasoning_effort": "high",
            "top_p": 0.9,
            "chat_template_kwargs": {"enable_thinking": true},
            "temperature": 1.0,
            "presence_penalty": 1.5,
        })
    );
    let responses = json!({"model": "m", "input": "hi", "reasoning": {"effort": "low"}});
    let sent = sent_switching(Route::Responses, &responses);
    assert_eq!(
        sent["chat_template_kwargs"],
        json!({"enable_thinking": true})
    );
    assert_eq!(sent["temperature"], json!(1.0));
}

#[test]
fn an_effort_of_none_or_minimal_turns_thinking_off_with_the_cards_other_sampling() {
    for effort in ["none", "minimal"] {
        let chat = json!({"model": "m", "messages": [], "reasoning_effort": effort});
        let sent = sent_switching(Route::ChatCompletions, &chat);
        assert_eq!(
            sent["chat_template_kwargs"],
            json!({"enable_thinking": false})
        );
        assert_eq!(sent["temperature"], json!(0.7));
        assert_eq!(sent["top_p"], json!(0.8));
        let responses = json!({"model": "m", "input": "hi", "reasoning": {"effort": effort}});
        let sent = sent_switching(Route::Responses, &responses);
        assert_eq!(
            sent["chat_template_kwargs"],
            json!({"enable_thinking": false})
        );
    }
}

#[test]
fn a_requests_own_enable_thinking_picks_the_mode_over_its_effort_and_gets_that_modes_sampling() {
    let own = json!({
        "model": "m",
        "messages": [],
        "reasoning_effort": "high",
        "chat_template_kwargs": {"enable_thinking": false},
    });
    let mut want = own.clone();
    want["model"] = json!("user.engine");
    want["temperature"] = json!(0.7);
    want["top_p"] = json!(0.8);
    want["presence_penalty"] = json!(1.5);
    assert_eq!(sent_switching(Route::ChatCompletions, &own), want);
    let on = json!({
        "model": "m",
        "messages": [],
        "top_p": 0.9,
        "chat_template_kwargs": {"enable_thinking": true},
    });
    let mut want = on.clone();
    want["model"] = json!("user.engine");
    want["temperature"] = json!(1.0);
    want["presence_penalty"] = json!(1.5);
    assert_eq!(sent_switching(Route::ChatCompletions, &on), want);
}

#[test]
fn the_mode_is_the_one_lemonade_and_llama_server_will_use_and_gets_that_modes_sampling() {
    let off = |route: Route, body: &Value| {
        let sent = sent_switching(route, body);
        assert_eq!(sent["temperature"], json!(0.7), "{body}: {sent}");
        assert_eq!(sent["top_p"], json!(0.8), "{body}: {sent}");
    };
    // Lemonade turns thinking off for a chat request's own enable_thinking or thinking of false,
    // whatever its effort, and llama-server for an effort of none or off, whatever its template switch.
    for chat in [
        json!({"model": "m", "messages": [], "enable_thinking": false, "reasoning_effort": "high"}),
        json!({"model": "m", "messages": [], "thinking": false, "reasoning_effort": "high"}),
        json!({"model": "m", "messages": [], "thinking": {"type": "disabled"}, "reasoning_effort": "high"}),
        json!({"model": "m", "messages": [], "reasoning_effort": "none", "chat_template_kwargs": {"enable_thinking": true}}),
        json!({"model": "m", "messages": [], "reasoning_effort": "off"}),
    ] {
        off(Route::ChatCompletions, &chat);
    }
    off(
        Route::Responses,
        &json!({"model": "m", "input": "hi", "reasoning": {"effort": "none"}, "chat_template_kwargs": {"enable_thinking": true}}),
    );
    // Lemonade takes enable_thinking over thinking, and turns nothing on for either.
    let on = json!({"model": "m", "messages": [], "enable_thinking": true, "thinking": false, "reasoning_effort": "high"});
    assert_eq!(
        sent_switching(Route::ChatCompletions, &on)["temperature"],
        json!(1.0)
    );
}

#[test]
fn requests_that_ask_for_no_mode_and_other_models_go_on_as_they_came() {
    let plain = json!({"model": "m", "messages": [], "reasoning_effort": "high"});
    let mut want = plain.clone();
    want["model"] = json!("user.engine");
    assert_eq!(sent(Route::ChatCompletions, &plain), want);
    let unasked = json!({"model": "m", "messages": []});
    let mut want = unasked.clone();
    want["model"] = json!("user.engine");
    assert_eq!(sent_switching(Route::ChatCompletions, &unasked), want);
    let messages = json!({"model": "m", "messages": [], "max_tokens": 8, "thinking": {"type": "enabled", "budget_tokens": 1024}});
    let mut want = messages.clone();
    want["model"] = json!("user.engine");
    assert_eq!(sent_switching(Route::Messages, &messages), want);
    // Lemonade drops a Messages request's chat template arguments, so its engine's own mode stands.
    let kwargs = json!({"model": "m", "messages": [], "max_tokens": 8, "chat_template_kwargs": {"enable_thinking": true}});
    let mut want = kwargs.clone();
    want["model"] = json!("user.engine");
    assert_eq!(sent_switching(Route::Messages, &kwargs), want);
}

#[test]
fn a_responses_body_of_the_most_fields_takes_its_cards_sampling_after_store_is_added() {
    let mut body = json!({"model": "m", "reasoning": {"effort": "high"}});
    for i in 2..MAX_FIELDS {
        body[format!("f{i}")] = json!(0);
    }
    let sent = sent_switching(Route::Responses, &body);
    assert_eq!(sent.as_object().unwrap().len(), MAX_FIELDS + 5);
    assert_eq!(sent["store"], json!(false));
    assert_eq!(sent["temperature"], json!(1.0));
}
