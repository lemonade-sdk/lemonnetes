//! An engine's answer, as a compromised engine may send it: read whole, an answer the gateway
//! renames is a JSON object naming only the client's model, and renames to itself. Streamed, in
//! chunks its first byte sizes, it reads as it does in one piece, each line, ended by a carriage
//! return, a line feed, or both, goes on as one line, and a renamed `data` line keeps its field and
//! line ending.

#![no_main]

use std::collections::HashMap;

use gateway::fields;
use gateway::server::Events;
use libfuzzer_sys::fuzz_target;
use serde::de::IgnoredAny;
use serde_json::value::RawValue;

const MODEL: &str = "Qwen3-0.6B";

/// A stream's lines, each with its ending, as the event stream format splits them: at a carriage
/// return and a line feed together, or at either alone.
fn lines(stream: &[u8]) -> Vec<&[u8]> {
    let (mut lines, mut start, mut at) = (Vec::new(), 0, 0);
    while at < stream.len() {
        let end = match stream[at] {
            b'\r' if stream.get(at + 1) == Some(&b'\n') => at + 2,
            b'\r' | b'\n' => at + 1,
            _ => {
                at += 1;
                continue;
            }
        };
        lines.push(&stream[start..end]);
        (start, at) = (end, end);
    }
    if start < stream.len() {
        lines.push(&stream[start..]);
    }
    lines
}

/// Checks an answer, or an event's data, that `with_model` renamed to `renamed`. Its fields stay
/// raw JSON, as the gateway keeps them, so a number past f64's range in one is no failure.
fn renamed_well(renamed: &str) {
    let answer: HashMap<String, &RawValue> =
        serde_json::from_str(renamed).expect("a renamed answer is a JSON object");
    let carried = ["message", "response"]
        .iter()
        .filter_map(|key| answer.get(*key))
        .filter_map(|value| serde_json::from_str::<HashMap<String, &RawValue>>(value.get()).ok());
    for object in [answer.clone()].into_iter().chain(carried) {
        if let Some(model) = object.get("model") {
            assert_eq!(
                serde_json::from_str::<String>(model.get()).ok().as_deref(),
                Some(MODEL),
                "an answer names another model: {renamed}"
            );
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

    let sent = lines(answer);
    let passed = lines(&once);
    assert_eq!(sent.len(), passed.len(), "lines merged or split");
    for (sent, passed) in sent.into_iter().zip(passed) {
        // Its field, a colon and a space, its value, and its ending.
        let text = [&b"\r\n"[..], b"\n", b"\r"]
            .iter()
            .find_map(|ending| sent.strip_suffix(*ending))
            .unwrap_or(sent);
        let ending = &sent[text.len()..];
        let renamed = text.strip_prefix(b"data:").and_then(|value| {
            let value = value.strip_prefix(b" ").unwrap_or(value);
            let renamed = fields::with_model(value, MODEL)?;
            if fields::within_depth(value).is_ok() {
                renamed_well(&renamed);
            }
            Some(
                [
                    &text[..text.len() - value.len()],
                    renamed.as_bytes(),
                    ending,
                ]
                .concat(),
            )
        });
        assert_eq!(
            passed,
            renamed.as_deref().unwrap_or(sent),
            "a line went on otherwise than renamed or as it came"
        );
    }
});
