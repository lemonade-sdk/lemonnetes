//! A request's headers, one `name: value` per line: the key the gateway reads is one a bearer
//! token or an x-api-key header carries, and no other header changes it; a key a client sends
//! either way reads back; and the body limit is at most the largest body, and is the
//! Content-Length a client sends.

#![no_main]

use control::KeyHash;
use gateway::server::{self, MAX_BODY};
use http::header::{AUTHORIZATION, CONTENT_LENGTH};
use http::{HeaderMap, HeaderName, HeaderValue};
use libfuzzer_sys::fuzz_target;

const X_API_KEY: HeaderName = HeaderName::from_static("x-api-key");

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

    let key = server::key(&headers);
    if let Some(key) = &key {
        let bearers = headers
            .get_all(AUTHORIZATION)
            .iter()
            .filter_map(|value| value.to_str().ok()?.strip_prefix("Bearer "));
        let mut carried = bearers.chain(
            headers
                .get_all(X_API_KEY)
                .iter()
                .filter_map(|value| value.to_str().ok()),
        );
        assert!(
            carried.any(|given| KeyHash::of(given.trim()) == *key),
            "a key no bearer token or x-api-key carries"
        );
    }
    let mut keys = HeaderMap::new();
    for name in [AUTHORIZATION, X_API_KEY] {
        for value in headers.get_all(&name) {
            keys.append(name.clone(), value.clone());
        }
    }
    assert_eq!(
        server::key(&keys),
        key,
        "a header besides the key's changed it"
    );

    // A key as a client sends it, from the input's printable characters.
    let sent: String = String::from_utf8_lossy(data)
        .chars()
        .filter(char::is_ascii_graphic)
        .take(64)
        .collect();
    if !sent.is_empty() {
        let expected = Some(KeyHash::of(&sent));
        let bearer = HeaderValue::from_str(&format!("Bearer {sent}")).expect("a printable value");
        let alone = HeaderMap::from_iter([(AUTHORIZATION, bearer)]);
        assert_eq!(server::key(&alone), expected, "a bearer token misread");
        let anthropic = HeaderValue::from_str(&sent).expect("a printable value");
        let alone = HeaderMap::from_iter([(X_API_KEY, anthropic)]);
        assert_eq!(server::key(&alone), expected, "an x-api-key misread");
    }

    let limit = server::body_limit(&headers, MAX_BODY);
    assert!(
        limit.is_none_or(|n| n <= MAX_BODY),
        "a limit past the largest body"
    );
    if !headers.contains_key(CONTENT_LENGTH) {
        assert_eq!(limit, Some(MAX_BODY));
    }
    // A Content-Length as a client sends it, on either side of the largest body.
    let declared = data
        .iter()
        .fold(0u64, |n, &b| n.wrapping_mul(31).wrapping_add(u64::from(b)))
        % (2 * MAX_BODY as u64);
    let sized = HeaderMap::from_iter([(CONTENT_LENGTH, HeaderValue::from(declared))]);
    assert_eq!(
        server::body_limit(&sized, MAX_BODY),
        usize::try_from(declared).ok().filter(|n| *n <= MAX_BODY),
        "Content-Length {declared} misread"
    );
});
