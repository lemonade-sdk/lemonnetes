//! A multipart form's parts, from its first byte's route, then its Content-Type up to a line
//! break, then its body: a form the gateway passes is built again as one that passes unchanged.

#![no_main]

use bytes::Bytes;
use futures::executor::block_on;
use gateway::fields::{self, Route};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&pick, rest)) = data.split_first() else {
        return;
    };
    let route = Route::ALL[usize::from(pick) % Route::ALL.len()];
    let Some(end) = rest.iter().position(|&b| b == b'\n') else {
        return;
    };
    let Ok(content_type) = std::str::from_utf8(&rest[..end]) else {
        return;
    };
    let body = Bytes::copy_from_slice(&rest[end + 1..]);
    let Ok(checked) = block_on(fields::check_form(route, Some(content_type), body)) else {
        return;
    };
    let sent = checked.body_for("user.engine", None);
    let again = block_on(fields::check_form(
        route,
        Some(&checked.content_type()),
        Bytes::from(sent.clone()),
    ))
    .unwrap_or_else(|refusal| panic!("the engine's form is refused: {}", refusal.code));
    assert_eq!(again.model, "user.engine");
    assert_eq!(again.body_for("user.engine", None), sent);
});
