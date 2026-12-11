//! An `/mcp` message, which the gateway passes to agentgateway as it came: one it passes reads the
//! same in a plain JSON parser, as agentgateway's, so a `tools/call` is never passed without the
//! tool decided being the one the call names, and each id is one a reply can carry.

#![no_main]

use std::collections::HashMap;

use gateway::server::mcp;
use libfuzzer_sys::fuzz_target;
use serde_json::Value;
use serde_json::value::RawValue;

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
    // Raw JSON, as the gateway reads its top-level fields, so a number past f64's range in params
    // is no failure.
    let object: HashMap<String, &RawValue> =
        serde_json::from_slice(data).expect("a passed message is a JSON object");
    assert_eq!(
        object
            .get("jsonrpc")
            .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
            .as_deref(),
        Some("2.0")
    );
    let id = object.get("id").map_or(Value::Null, |raw| {
        serde_json::from_str(raw.get()).expect("a passed message's id is a number or a string")
    });
    assert_eq!(id, message.id);
    match object.get("method") {
        Some(method) => {
            let call =
                serde_json::from_str::<String>(method.get()).ok().as_deref() == Some("tools/call");
            assert_eq!(
                call,
                message.tool.is_some(),
                "a tools/call passed undecided"
            );
            assert!(message.empty.is_none() || !call);
            if let Some(tool) = &message.tool {
                let params: HashMap<String, &RawValue> = object
                    .get("params")
                    .and_then(|raw| serde_json::from_str(raw.get()).ok())
                    .expect("a passed call has params");
                let name = params
                    .get("name")
                    .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
                    .expect("a passed call names its tool");
                let named = name.split_once('_').map_or(name.as_str(), |(tool, _)| tool);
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
