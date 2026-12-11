//! A request's headers, one `name: value` per line: the key the gateway reads is the bearer
//! token's, or without one the x-api-key's, and its body limit is the Content-Length, at most the
//! largest body.

#![no_main]

use control::KeyHash;
use gateway::server::{self, MAX_BODY};
use http::{HeaderMap, HeaderName, HeaderValue};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut headers = HeaderMap::new();
    for line in data.split(|&b| b == b'\n') {
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            continue;
        };
        let (name, value) = (&line[..colon], line[colon + 1..].trim_ascii_start());
        if let (Ok(name), Ok(value)) =
            (HeaderName::from_bytes(name), HeaderValue::from_bytes(value))
        {
            headers.append(name, value);
        }
    }
    let first = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let given = |key: &str| {
        Some(key.trim())
            .filter(|key| !key.is_empty())
            .map(KeyHash::of)
    };
    let expected = match first("authorization").and_then(|value| value.strip_prefix("Bearer ")) {
        Some(bearer) => given(bearer),
        None => first("x-api-key").and_then(given),
    };
    assert_eq!(server::key(&headers), expected);
    let limit = server::body_limit(&headers, MAX_BODY);
    match headers.get("content-length") {
        None => assert_eq!(limit, Some(MAX_BODY)),
        Some(value) => {
            let declared = value.to_str().ok().and_then(|v| v.parse::<usize>().ok());
            assert_eq!(limit, declared.filter(|n| *n <= MAX_BODY));
        }
    }
});
