//! An engine's answer, as a compromised engine may send it: read whole, an answer the gateway
//! gives its client is a JSON object naming only the client's model and nothing of its prompt's
//! cache or timing, and gives itself again unchanged. Streamed, in chunks its first byte sizes, it
//! reads as it does in one piece, each line, ended by a carriage return, a line feed, or both, goes
//! on as one line, and a rewritten `data` line keeps its field and line ending. A call of a
//! namespace's function the request offered goes back under its own name.

#![no_main]

use std::collections::HashMap;
use std::sync::LazyLock;

use gateway::fields;
use gateway::stream::Events;
use libfuzzer_sys::fuzz_target;
use serde::de::IgnoredAny;
use serde_json::value::RawValue;

const MODEL: &str = "Qwen3-0.6B";
/// The flat name a Codex request's namespace function reaches the engine under.
const FLAT: &str = "mcp__l8s__run_code";

/// The names of a Codex request's namespace function, as the gateway checked it.
static NAMESPACED: LazyLock<fields::Namespaced> = LazyLock::new(|| {
    let body = r#"{"model": "m", "input": "hi", "tools": [{"type": "namespace", "name": "mcp__l8s", "tools": [{"type": "function", "name": "run_code"}]}]}"#;
    let checked = fields::check(fields::Route::Responses, body.as_bytes());
    checked.expect("a Codex request passes").namespaced
});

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

/// Checks an answer, or an event's data, that `for_client` rewrote to `renamed`. Its fields stay
/// raw JSON, as the gateway keeps them, so a number past f64's range in one is no failure. The
/// cache's fields are looked up by key, since a reply's text may hold their names.
fn renamed_well(renamed: &str) {
    let answer: HashMap<String, &RawValue> =
        serde_json::from_str(renamed).expect("a renamed answer is a JSON object");
    let carried = ["message", "response"]
        .iter()
        .filter_map(|key| answer.get(*key))
        .filter_map(|value| serde_json::from_str::<HashMap<String, &RawValue>>(value.get()).ok());
    for object in [answer.clone()].into_iter().chain(carried) {
        let items = object.get("output").and_then(|output| {
            serde_json::from_str::<Vec<HashMap<String, &RawValue>>>(output.get()).ok()
        });
        let item = object
            .get("item")
            .and_then(|item| serde_json::from_str::<HashMap<String, &RawValue>>(item.get()).ok());
        for item in items.into_iter().flatten().chain(item) {
            let text = |key: &str| {
                item.get(key)
                    .and_then(|v| serde_json::from_str::<String>(v.get()).ok())
            };
            assert!(
                !(text("type").as_deref() == Some("function_call")
                    && text("name").as_deref() == Some(FLAT)),
                "a call reached the client under its flat name: {renamed}"
            );
        }
        if let Some(model) = object.get("model") {
            assert_eq!(
                serde_json::from_str::<String>(model.get()).ok().as_deref(),
                Some(MODEL),
                "an answer names another model: {renamed}"
            );
        }
        for field in ["timings", "prompt_progress"] {
            assert!(
                !object.contains_key(field),
                "{field} reached the client: {renamed}"
            );
        }
        if let Some(usage) = object.get("usage")
            && let Ok(usage) = serde_json::from_str::<HashMap<String, &RawValue>>(usage.get())
        {
            for field in [
                "prompt_tokens_details",
                "input_tokens_details",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
            ] {
                assert!(
                    !usage.contains_key(field),
                    "usage's {field} reached the client: {renamed}"
                );
            }
        }
    }
    let again = fields::for_client(renamed.as_bytes(), MODEL, &NAMESPACED)
        .expect("a rewritten answer reads again");
    assert_eq!(
        again.as_deref().unwrap_or(renamed),
        renamed,
        "rewriting twice changed it"
    );
}

/// A line's `data` value, as the gateway reads a line: its field is what comes before the first
/// colon, or the whole line without one, and its value what follows, less one space.
fn data_value(text: &[u8]) -> Option<&[u8]> {
    let (field, value) = text.split_at(text.iter().position(|b| *b == b':').unwrap_or(text.len()));
    let value = value.strip_prefix(b":").unwrap_or(value);
    (field == b"data").then(|| value.strip_prefix(b" ").unwrap_or(value))
}

/// What the gateway passes on of a streamed line's `data`: rewritten, as it came, or nothing, if it
/// can't be read. `[DONE]` goes on as it came.
fn passed_data(value: &[u8]) -> Result<Option<String>, fields::Unreadable> {
    if value == b"[DONE]" {
        return Ok(None);
    }
    fields::for_client(value, MODEL, &NAMESPACED)
}

fuzz_target!(|data: &[u8]| {
    let Some((&size, answer)) = data.split_first() else {
        return;
    };

    // Read whole. A body nested past the gateway's depth may outrun a plain parser's.
    let shallow = fields::within_depth(answer).is_ok();
    match fields::for_client(answer, MODEL, &NAMESPACED) {
        Ok(Some(renamed)) if shallow => renamed_well(&renamed),
        // Nothing to rewrite, so the answer goes on as it came.
        Ok(None) if shallow => {
            renamed_well(std::str::from_utf8(answer).expect("an answer passed as it came is UTF-8"))
        }
        _ => {}
    }
    // serde_json leaves the text of skipped strings unchecked, so this checks JSON's syntax alone.
    if fields::carries_output(answer) {
        assert!(
            !shallow || serde_json::from_slice::<IgnoredAny>(answer).is_ok(),
            "read output from what isn't JSON"
        );
    }

    // Streamed.
    let mut whole = Events::new(MODEL.to_owned(), NAMESPACED.clone());
    let Ok(mut once) = whole.read(answer) else {
        return;
    };
    once.extend(whole.rest());
    let mut chunked = Events::new(MODEL.to_owned(), NAMESPACED.clone());
    let mut pieces = Vec::new();
    for chunk in answer.chunks(usize::from(size) % 64 + 1) {
        pieces.extend(
            chunked
                .read(chunk)
                .expect("a chunk failed to read, the whole didn't"),
        );
    }
    pieces.extend(chunked.rest());
    assert_eq!(once, pieces, "chunks read otherwise than the whole");
    assert_eq!(whole.ended, chunked.ended);
    assert_eq!(whole.first_output.is_some(), chunked.first_output.is_some());

    let mut sent = lines(answer);
    // A last line left open, with data that can't be read, is withheld.
    if let Some(last) = sent.last()
        && !last.ends_with(b"\n")
        && !last.ends_with(b"\r")
        && let Some(value) = data_value(last)
        && passed_data(value).is_err()
    {
        sent.pop();
    }
    let passed = lines(&once);
    assert_eq!(sent.len(), passed.len(), "lines merged or split");
    for (sent, passed) in sent.into_iter().zip(passed) {
        // Its field, a colon and a space, its value, and its ending.
        let text = [&b"\r\n"[..], b"\n", b"\r"]
            .iter()
            .find_map(|ending| sent.strip_suffix(*ending))
            .unwrap_or(sent);
        let ending = &sent[text.len()..];
        let renamed = data_value(text).and_then(|value| {
            let renamed = passed_data(value).expect("a line the stream passed reads")?;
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
