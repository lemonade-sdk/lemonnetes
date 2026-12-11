//! An `/mcp` message, which the gateway passes to agentgateway as it came: one it passes reads the
//! same in a plain JSON parser, as agentgateway's, so a `tools/call` is never passed without the
//! tool decided being the one the call names, and each id is one a reply can carry.

#![no_main]

use gateway::server::mcp;
use libfuzzer_sys::fuzz_target;
use serde_json::Value;

fuzz_target!(|data: &[u8]| {
    let checked = mcp::check(data);
    let id = match &checked {
        Ok(message) => &message.id,
        Err((_, id)) => id,
    };
    assert!(
        matches!(id, Value::Null | Value::Number(_) | Value::String(_)),
        "a reply's id built from the client's: {id}"
    );
    let Ok(message) = checked else {
        return;
    };
    let parsed: Value = serde_json::from_slice(data).expect("a passed message is JSON");
    let object = parsed.as_object().expect("a passed message is an object");
    assert_eq!(object.get("jsonrpc"), Some(&Value::from("2.0")));
    assert_eq!(object.get("id").unwrap_or(&Value::Null), &message.id);
    match object.get("method") {
        Some(method) => {
            let call = method == "tools/call";
            assert_eq!(
                call,
                message.tool.is_some(),
                "a tools/call passed undecided"
            );
            assert!(message.empty.is_none() || !call);
            if let Some(tool) = &message.tool {
                let name = parsed["params"]["name"]
                    .as_str()
                    .expect("a passed call names its tool");
                let named = name.split_once('_').map_or(name, |(tool, _)| tool);
                assert_eq!(tool, named, "a call decided for another tool");
            }
        }
        None => {
            assert!(message.tool.is_none() && message.empty.is_none());
            assert!(object.contains_key("id"), "a response without an id");
            assert_ne!(
                object.contains_key("result"),
                object.contains_key("error"),
                "a response with both or neither of result and error"
            );
        }
    }
});
