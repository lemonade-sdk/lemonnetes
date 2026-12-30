//! What reading a request's body allocates, counted by this test binary's allocator.

use std::alloc::System;

use control::ThinkingSwitch;
use gateway::fields::{self, Route};
use gateway::mcp;
use serde_json::{Map, json};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[test]
fn values_a_request_holds_are_read_without_building_a_tree_of_them() {
    let zeros = format!("[{}0]", "0,".repeat(1 << 20));
    let sampling = |t: f64| Map::from_iter([("temperature".to_owned(), json!(t))]);
    let switch = ThinkingSwitch {
        off: sampling(0.7),
        on: sampling(1.0),
    };
    let bodies = [
        format!(r#"{{"model":"m","messages":[],"enable_thinking":{zeros}}}"#),
        format!(r#"{{"model":"m","messages":[],"thinking":{zeros}}}"#),
        format!(r#"{{"model":"m","messages":[],"thinking":{{"type":"enabled","x":{zeros}}}}}"#),
    ];
    for body in &bodies {
        let region = Region::new(GLOBAL);
        let sent = fields::for_engine(Route::ChatCompletions, body.as_bytes(), "e", Some(&switch));
        let allocated = region.change().bytes_allocated;
        assert!(sent.is_some());
        assert!(
            allocated < 4 * body.len(),
            "{allocated} for {} bytes",
            body.len()
        );
    }
    let kwargs = format!(r#"{{"model":"m","messages":[],"chat_template_kwargs":{{"x":{zeros}}}}}"#);
    let region = Region::new(GLOBAL);
    let refused = fields::check(Route::ChatCompletions, kwargs.as_bytes()).is_err();
    let allocated = region.change().bytes_allocated;
    assert!(refused);
    assert!(
        allocated < 4 * kwargs.len(),
        "{allocated} for {} bytes",
        kwargs.len()
    );
    // A tool call's long string id is left out of its audit line before it's parsed.
    let call = format!(
        r#"{{"jsonrpc":"2.0","id":"{zeros}","method":"tools/call","params":{{"name":"t_x"}}}}"#
    );
    let message = mcp::check(call.as_bytes()).unwrap();
    let region = Region::new(GLOBAL);
    let logged = message.logged_id();
    let allocated = region.change().bytes_allocated;
    assert_eq!(logged, None);
    assert!(allocated < 1024, "{allocated} for {} bytes", call.len());
}
