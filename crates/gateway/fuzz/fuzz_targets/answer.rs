//! An engine's answer, as a compromised engine may send it: read whole, an answer the gateway
//! renames is a JSON object naming only the client's model, and renames to itself. Streamed, in
//! chunks its first byte sizes, it reads as it does in one piece, each line goes on as one line,
//! and a renamed `data` line keeps its field and line ending.

#![no_main]

use gateway::fields;
use gateway::server::Events;
use libfuzzer_sys::fuzz_target;
use serde::de::IgnoredAny;
use serde_json::Value;

const MODEL: &str = "Qwen3-0.6B";

/// Checks an answer, or an event's data, that `with_model` renamed to `renamed`.
fn renamed_well(renamed: &str) {
    let parsed: Value = serde_json::from_str(renamed).expect("a renamed answer is JSON");
    let object = parsed.as_object().expect("a renamed answer is an object");
    for carried in [Some(&parsed), object.get("message"), object.get("response")]
        .into_iter()
        .flatten()
    {
        if let Some(model) = carried.get("model") {
            assert_eq!(model, MODEL, "an answer names another model: {renamed}");
        }
    }
    assert_eq!(
        fields::with_model(renamed.as_bytes(), MODEL).as_deref(),
        Some(renamed),
        "renaming twice changed it"
    );
}

fuzz_target!(|data: &[u8]| {
    let Some((&size, answer)) = data.split_first() else {
        return;
    };

    // Read whole. A body nested past the gateway's depth may outrun a plain parser's.
    let shallow = fields::within_depth(answer).is_ok();
    if let Some(renamed) = fields::with_model(answer, MODEL)
        && shallow
    {
        renamed_well(&renamed);
    }
    // serde_json leaves the text of skipped strings unchecked, so this checks JSON's syntax alone.
    if fields::usage(answer).is_some() || fields::carries_output(answer) {
        assert!(
            !shallow || serde_json::from_slice::<IgnoredAny>(answer).is_ok(),
            "read usage or output from what isn't JSON"
        );
    }

    // Streamed.
    let mut whole = Events::new(MODEL.to_owned());
    let Some(mut once) = whole.read(answer) else {
        return;
    };
    once.extend(whole.rest());
    let mut chunked = Events::new(MODEL.to_owned());
    let mut pieces = Vec::new();
    for chunk in answer.chunks(usize::from(size) % 64 + 1) {
        pieces.extend(
            chunked
                .read(chunk)
                .expect("a chunk's line was too long, the whole's not"),
        );
    }
    pieces.extend(chunked.rest());
    assert_eq!(once, pieces, "chunks read otherwise than the whole");
    assert_eq!(whole.ended, chunked.ended);
    assert_eq!(whole.usage, chunked.usage);
    assert_eq!(whole.first_output.is_some(), chunked.first_output.is_some());

    let sent: Vec<&[u8]> = answer.split_inclusive(|b| *b == b'\n').collect();
    let passed: Vec<&[u8]> = once.split_inclusive(|b| *b == b'\n').collect();
    assert_eq!(sent.len(), passed.len(), "lines merged or split");
    for (sent, passed) in sent.into_iter().zip(passed) {
        if sent == passed {
            continue;
        }
        // The event stream format's line: its field, a colon and a space, its value, and its ending.
        let text = sent.strip_suffix(b"\n").unwrap_or(sent);
        let text = text.strip_suffix(b"\r").unwrap_or(text);
        let ending = &sent[text.len()..];
        let value = text
            .strip_prefix(b"data:")
            .expect("a line besides data changed");
        let value = value.strip_prefix(b" ").unwrap_or(value);
        let head = &text[..text.len() - value.len()];
        assert!(passed.starts_with(head) && passed.ends_with(ending));
        let renamed = std::str::from_utf8(&passed[head.len()..passed.len() - ending.len()])
            .expect("renamed data is text");
        if fields::within_depth(value).is_ok() {
            renamed_well(renamed);
        }
    }
});
