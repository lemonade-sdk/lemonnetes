use std::convert::Infallible;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use bytes::Bytes;
use futures::stream::{self, StreamExt};
use http_body::Frame;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use tokio::time::Instant;

use super::*;
use crate::harness::*;

type Frames = StreamBody<stream::Iter<std::vec::IntoIter<Result<Frame<Bytes>, Infallible>>>>;

/// An engine's answer sent at once as `frames`, split where `|` is.
fn frames(frames: &str) -> Frames {
    let split: Vec<_> = (frames.split('|'))
        .map(|text| Ok(Frame::data(Bytes::copy_from_slice(text.as_bytes()))))
        .collect();
    StreamBody::new(stream::iter(split))
}

#[tokio::test]
async fn an_answer_is_whole_at_its_last_frame_though_nothing_polls_past_it() {
    let (mut body, ends) = tracked(Full::new(Bytes::from_static(b"data: [DONE]\n\n")));
    assert!(matches!(body.frame().await, Some(Ok(_))));
    assert_eq!(*ends.lock().unwrap(), [true]);
    assert!(body.frame().await.is_none());
    drop(body);
    assert_eq!(*ends.lock().unwrap(), [true]);
}

#[tokio::test]
async fn an_empty_answer_is_whole_only_if_it_isnt_an_event_stream() {
    let (mut body, ends) = tracked(Empty::<Bytes>::new());
    assert!(!http_body::Body::is_end_stream(&body));
    assert!(matches!(body.frame().await, Some(Err(_))));
    assert_eq!(*ends.lock().unwrap(), [false]);
    // hyper never polls a body that says it's at its end, which would leave its end to its drop.
    let (mut body, ends) = passed(Empty::<Bytes>::new(), false);
    assert!(!http_body::Body::is_end_stream(&body));
    assert!(body.frame().await.is_none());
    assert_eq!(*ends.lock().unwrap(), [true]);
}

#[tokio::test]
async fn an_answer_that_ends_without_saying_so_ahead_is_whole_at_its_end() {
    let (mut body, ends) = tracked(frames("data: {\"n\": 1}\n\n|data: [DONE]\n\n"));
    assert!(matches!(body.frame().await, Some(Ok(_))));
    assert!(matches!(body.frame().await, Some(Ok(_))));
    assert!(ends.lock().unwrap().is_empty());
    assert!(body.frame().await.is_none());
    assert_eq!(*ends.lock().unwrap(), [true]);
}

#[tokio::test]
async fn an_answer_is_whole_only_if_its_last_event_ends_it_and_cut_unless_one_ends_it_or_reports_an_error() {
    let start = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"content\":[]}}\n\n";
    let anthropic_stop = format!("{start}|event: message_st|op\ndata: {{\"type\":\"message_stop\"}}\n\n");
    let anthropic_error =
        format!("{start}|event: error\ndata: {{\"type\":\"error\",\"error\":{{\"type\":\"api_error\"}}}}\n\n");
    // "failed": not whole, but its client isn't cut off, as the answer says why itself.
    for (sent, outcome) in [
        ("data: {}\n\n|data: [DO|NE]\n\n", "whole"),
        ("data: [DONE]\r\n\r\n: ping\n\n", "whole"),
        (anthropic_stop.as_str(), "whole"),
        ("data: {}\n\n", "cut"),
        ("data: {\"error\":{\"message\":\"failed\"}}\n\n", "failed"),
        (anthropic_error.as_str(), "failed"),
        ("data: {\"error\":{\"message\":\"failed\"}}\n\ndata: {}\n\n", "cut"),
        ("data: [DONE]\n\ndata: {}\n\n", "cut"),
        ("data: [DONE]\n\ndata: {}\n", "whole"),
        ("data: {}\n\ndata: [DONE]\n", "cut"),
        ("event: response.completed\ndata: {}\n\n", "whole"),
        ("event: response.incomplete\ndata: {}\n\n", "whole"),
        ("event: response.output_text.delta\ndata: {}\n\n", "cut"),
    ] {
        let (body, ends) = tracked(frames(sent));
        assert_eq!(body.collect().await.is_err(), outcome == "cut", "{sent:?}");
        assert_eq!(*ends.lock().unwrap(), [outcome == "whole"], "{sent:?}");
    }
}

#[tokio::test]
async fn each_streamed_line_goes_on_once_whole_with_the_clients_model_and_all_else_as_it_came() {
    let long = "x".repeat(MAX_ANSWER + 1);
    for (sent, out, whole) in [
        (
            "data: {\"model\":\"user.|engine-finance\",\"choices\":[]}\r\n|\r\n: ping\n\ndata: [DO|NE]\n\n",
            vec![
                "data: {\"model\":\"Qwen3-0.6B\",\"choices\":[]}\r\n",
                "\r\n: ping\n\n",
                "data: [DONE]\n\n",
            ],
            true,
        ),
        (
            "data:{\"model\":\"user.engine-finance\"}\n\ndata:{\"choi",
            vec!["data:{\"model\":\"Qwen3-0.6B\"}\n\n"],
            false,
        ),
        (
            "data: {\"model\":\"user.engine-finance\"}",
            vec!["data: {\"model\":\"Qwen3-0.6B\"}"],
            false,
        ),
        (long.as_str(), vec![], false),
    ] {
        let (mut body, ends) = tracked(frames(sent));
        let mut received = Vec::new();
        let cut = loop {
            match body.frame().await {
                Some(Ok(frame)) => received.push(frame.into_data().unwrap()),
                Some(Err(_)) => break true,
                None => break false,
            }
        };
        assert_eq!(received, out, "{sent:.80}");
        assert_eq!(cut, !whole, "{sent:.80}");
        assert_eq!(*ends.lock().unwrap(), [whole], "{sent:.80}");
    }
}

#[test]
fn a_carriage_return_ends_a_streamed_line_as_a_line_feed_does() {
    let usage = "data: {\"model\":\"user.engine-finance\",\"usage\":{\"prompt_tokens\":3}}";
    let out = "data: {\"model\":\"Qwen3-0.6B\",\"usage\":{\"prompt_tokens\":3}}";
    for (chunks, out) in [
        (format!("{usage}\rdata: [DONE]\r\r"), format!("{out}\rdata: [DONE]\r\r")),
        (
            format!("{usage}\r|\ndata: [DONE]\r|\n\r|\n"),
            format!("{out}\r\ndata: [DONE]\r\n\r\n"),
        ),
    ] {
        let mut events = Events::new("Qwen3-0.6B".to_owned(), Namespaced::default());
        let mut passed = Vec::new();
        for chunk in chunks.split('|') {
            passed.extend(events.read(chunk.as_bytes()).unwrap());
        }
        passed.extend(events.rest());
        assert_eq!(String::from_utf8(passed).unwrap(), out, "{chunks:?}");
        assert!(events.ended, "{chunks:?}");
    }
}

#[tokio::test]
async fn an_answer_the_client_leaves_before_its_end_is_not_whole() {
    let first = Ok::<_, Infallible>(Frame::data(Bytes::from_static(b"data: {\"n\": 1}\n\n")));
    let frames = stream::iter([first]).chain(stream::pending());
    let (mut body, ends) = tracked(StreamBody::new(frames));
    assert!(matches!(body.frame().await, Some(Ok(_))));
    assert!(ends.lock().unwrap().is_empty());
    drop(body);
    assert_eq!(*ends.lock().unwrap(), [false]);
}

#[tokio::test]
async fn an_answer_cut_by_an_error_is_not_whole() {
    let frames = stream::iter([Err::<Frame<Bytes>, BoxError>("connection reset".into())]);
    let (mut body, ends) = tracked(StreamBody::new(frames));
    assert!(matches!(body.frame().await, Some(Err(_))));
    drop(body);
    assert_eq!(*ends.lock().unwrap(), [false]);
}

#[tokio::test]
async fn a_pumped_answer_ends_with_its_engine_though_its_client_has_read_none_of_it() {
    let answer = Bytes::from_static(b"data: {\"n\": 1}\n\ndata: [DONE]\n\n");
    let (body, ends) = tracked(Full::new(answer.clone()));
    let unread = pumped(body, ());
    assert_eq!(ended(&ends).await, [true], "ended, with nothing read");
    assert_eq!(unread.collect().await.unwrap().to_bytes(), answer);
}

#[tokio::test]
async fn a_pumped_piece_holds_no_more_memory_than_its_length_though_its_event_shrank() {
    let mut event = br#"data: {"choices": [], "timings": {"x": ""#.to_vec();
    event.resize(event.len() + (4 << 20), b'a');
    event.extend_from_slice(b"\"}}\n\n");
    let (body, _ends) = tracked(Full::new(Bytes::from(event)));
    let data = pumped(body, ()).frame().await.unwrap().unwrap();
    let data = data.into_data().unwrap();
    assert_eq!(data, Bytes::from_static(b"data: {\"choices\":[]}\n\n"));
    let held = data.try_into_mut().unwrap().capacity();
    assert_eq!(held, 22, "a piece of 22 bytes holds {held}");
}

#[tokio::test]
async fn a_pumped_answer_longer_than_the_tail_ends_only_as_its_client_reads_it() {
    let line = |fill: &str| format!("data: {{\"x\": \"{}\"}}\n\n", fill.repeat(TAIL - 13));
    let sent = format!("{}|{}|data: [DONE]\n\n", line("a"), line("b"));
    let (body, ends) = tracked(frames(&sent));
    let mut unread = pumped(body, ());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(ends.lock().unwrap().is_empty(), "the rest waits for room");
    let mut read = Vec::new();
    while let Some(frame) = unread.frame().await {
        let data = frame.unwrap().into_data().unwrap();
        assert!(data.len() <= TAIL, "{}", data.len());
        read.extend_from_slice(&data);
    }
    assert_eq!(ended(&ends).await, [true]);
    assert!(read.ends_with(b"data: [DONE]\n\n"));
}

#[tokio::test]
async fn a_pumped_answer_whose_client_leaves_ends_at_once_as_not_whole() {
    let first = Ok::<_, Infallible>(Frame::data(Bytes::from_static(b"data: {\"n\": 1}\n\n")));
    let frames = stream::iter([first]).chain(stream::pending());
    let (body, ends) = tracked(StreamBody::new(frames));
    let mut unread = pumped(body, ());
    assert!(unread.frame().await.is_some());
    drop(unread);
    assert_eq!(ended(&ends).await, [false]);
}

#[tokio::test(start_paused = true)]
async fn a_messages_stream_gets_pings_while_its_engine_is_silent_between_events_and_none_inside_one() {
    // What the engine sends after a silence, what after another of 2.5 s, and what the client
    // gets: pings, and the engine's frames.
    for (silent, first, rest, given) in [
        (
            3500,
            "event: message_start\ndata: {\"type\":\"message_start\"}\n\nevent: content_block_delta\n",
            "data: {}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            "ping ping ping engine engine",
        ),
        (
            0,
            "event: message_start\rdata: {}\r\r",
            "event: message_stop\rdata: {\"type\":\"message_stop\"}\r\r",
            "engine ping ping engine",
        ),
        (
            0,
            "event: message_start\ndata: {}\r",
            "\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            "engine engine",
        ),
    ] {
        let answer = stream::once(async move {
            tokio::time::sleep(Duration::from_millis(silent)).await;
            Ok::<_, Infallible>(Frame::data(Bytes::from_static(first.as_bytes())))
        })
        .chain(stream::once(async move {
            tokio::time::sleep(Duration::from_millis(2500)).await;
            Ok(Frame::data(Bytes::from_static(rest.as_bytes())))
        }));
        let (mut body, ends) = streamed(StreamBody::new(Box::pin(answer)), IDLE, true);
        let (mut got, mut engine) = (Vec::new(), Vec::new());
        while let Some(frame) = body.frame().await {
            let data = frame.unwrap().into_data().unwrap();
            if data.as_ref() == PING {
                got.push("ping");
            } else {
                got.push("engine");
                engine.extend_from_slice(&data);
            }
        }
        assert_eq!(got.join(" "), given, "{first:?}");
        assert_eq!(String::from_utf8(engine).unwrap(), format!("{first}{rest}"));
        assert_eq!(*ends.lock().unwrap(), [true], "{first:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_first_token_clock_starts_at_the_first_generated_output_on_every_api() {
    // Each API's events before any output, as if sent before prefill, then its first output.
    for (early, output) in [
        (
            "data: {\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":null}}]}\n\n",
            "data: {\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"The\"}}]}\n\ndata: [DONE]\n\n",
        ),
        (
            "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"output\":[]}}\n\nevent: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"message\",\"content\":[]}}\n\nevent: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"\"}\n\n",
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"The\"}\n\ndata: [DONE]\n\n",
        ),
        (
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"content\":[]}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"The\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ),
    ] {
        let frames = stream::iter(
            [early, ": ping\n\n"].map(|text| Ok::<_, Infallible>(Frame::data(Bytes::from_static(text.as_bytes())))),
        )
        .chain(stream::once(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            Ok(Frame::data(Bytes::from_static(output.as_bytes())))
        }));
        let firsts = Arc::new(StdMutex::new(Vec::new()));
        let seen = Arc::clone(&firsts);
        let started = Instant::now();
        let end: End = Box::new(move |ended| {
            seen.lock().unwrap().push(ended.first_output);
            Ok(())
        });
        let mut body = Passed::new(StreamBody::new(Box::pin(frames)), IDLE, None, Some(end)).events(
            "Qwen3-0.6B".to_owned(),
            Namespaced::default(),
            true,
        );
        let mut pings = 0;
        while let Some(frame) = body.frame().await {
            pings += usize::from(frame.unwrap().into_data().unwrap().as_ref() == PING);
        }
        assert_eq!(pings, 1, "{early}");
        assert_eq!(
            *firsts.lock().unwrap(),
            [Some(started + Duration::from_secs(2))],
            "{early}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_messages_stream_ends_as_not_whole_after_its_silence_bound_despite_pings() {
    let frames = stream::pending::<Result<Frame<Bytes>, Infallible>>();
    let (mut body, ends) = streamed(StreamBody::new(frames), Duration::from_secs(5), true);
    let started = Instant::now();
    let mut pings = 0;
    while let Some(Ok(frame)) = body.frame().await {
        assert_eq!(frame.into_data().unwrap().as_ref(), PING);
        pings += 1;
    }
    assert_eq!(pings, 4);
    assert_eq!(started.elapsed(), Duration::from_secs(5));
    assert_eq!(*ends.lock().unwrap(), [false]);
}

#[tokio::test(start_paused = true)]
async fn an_engine_silent_for_the_idle_timeout_ends_its_answer_as_not_whole_whether_events_or_passed() {
    for (text, events) in [(": ping\n\n", true), ("RIFF", false)] {
        let first = Ok::<_, Infallible>(Frame::data(Bytes::from_static(text.as_bytes())));
        let frames = StreamBody::new(stream::iter([first]).chain(stream::pending()));
        let (mut body, ends) = if events { tracked(frames) } else { passed(frames, false) };
        assert!(matches!(body.frame().await, Some(Ok(_))), "{text:?}");
        let started = Instant::now();
        assert!(matches!(body.frame().await, Some(Err(_))), "{text:?}");
        assert_eq!(started.elapsed(), IDLE, "{text:?}");
        assert_eq!(*ends.lock().unwrap(), [false], "{text:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_passed_answer_is_bounded_by_its_silence_and_not_its_length() {
    let frames = stream::iter(0..3).then(|_| async {
        tokio::time::sleep(IDLE / 2).await;
        Ok::<_, Infallible>(Frame::data(Bytes::from_static(b"RIFF")))
    });
    let (body, ends) = passed(StreamBody::new(Box::pin(frames)), false);
    let started = Instant::now();
    assert_eq!(body.collect().await.unwrap().to_bytes(), "RIFFRIFFRIFF");
    assert!(started.elapsed() > IDLE);
    assert_eq!(*ends.lock().unwrap(), [true]);
}

#[tokio::test]
async fn a_passed_answer_refused_at_its_end_ends_with_an_error_in_place_of_its_last_frame() {
    let (mut body, ends) = passed(Full::new(Bytes::from_static(b"RIFF")), true);
    assert!(matches!(body.frame().await, Some(Err(_))));
    assert_eq!(*ends.lock().unwrap(), [true]);
    let (mut body, ends) = passed(frames("RIFF"), true);
    assert!(matches!(body.frame().await, Some(Ok(_))));
    assert!(matches!(body.frame().await, Some(Err(_))));
    assert_eq!(*ends.lock().unwrap(), [true]);
    let (body, ends) = passed(Empty::<Bytes>::new(), false);
    drop(body);
    assert_eq!(*ends.lock().unwrap(), [false], "a client gone first");
}

fn tracked<B>(inner: B) -> (Passed<B>, Arc<StdMutex<Vec<bool>>>) {
    streamed(inner, IDLE, false)
}

fn passed<B>(inner: B, refuse: bool) -> (Passed<B>, Arc<StdMutex<Vec<bool>>>) {
    let ends = Arc::new(StdMutex::new(Vec::new()));
    let seen = Arc::clone(&ends);
    let end: End = Box::new(move |ended| {
        seen.lock().unwrap().push(ended.whole);
        if refuse { Err("refused".into()) } else { Ok(()) }
    });
    (Passed::new(inner, IDLE, None, Some(end)), ends)
}

#[tokio::test(start_paused = true)]
async fn a_stream_is_held_past_its_comments_until_its_first_event_or_the_silence_bound() {
    let ping = || Ok::<_, Infallible>(Frame::data(Bytes::from_static(b": ping\n\n")));
    let event = || Ok(Frame::data(Bytes::from_static(b"data: {}\n\n")));
    let pinging = || {
        stream::repeat_with(ping).then(|frame| async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            frame
        })
    };
    let response = |body| {
        Response::builder()
            .header(CONTENT_TYPE, "text/event-stream")
            .body(StreamBody::new(body))
            .unwrap()
    };
    let route = Route::ChatCompletions;

    let begins = pinging().take(3).chain(stream::iter([event()])).boxed();
    let begun_ = begun(response(begins), IDLE, route).await.unwrap();
    let body = begun_.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body, ": ping\n\n: ping\n\n: ping\n\ndata: {}\n\n", "nothing is lost");

    for (kind, moves) in [
        ("model_not_loaded", true),
        ("backend_error", true),
        ("exceed_context_size_error", false),
    ] {
        // In two pieces, as a read may end anywhere.
        let error = format!("data: {{\"error\":{{\"message\":\"m\",\"type\":\"{kind}\"}}}}\n\n");
        let (start, end) = error.split_at(20);
        let pieces = [start, end].map(|p| Ok(Frame::data(Bytes::copy_from_slice(p.as_bytes()))));
        let errs = pinging().take(1).chain(stream::iter(pieces)).boxed();
        let passed = begun(response(errs), IDLE, route).await;
        assert_eq!(passed.is_none(), moves, "{kind}");
    }

    let dies = pinging().take(3).boxed();
    assert!(begun(response(dies), IDLE, route).await.is_none());

    let started = Instant::now();
    let slow = begun(response(pinging().boxed()), IDLE, route).await;
    assert!(slow.is_some(), "a long prompt isn't a failure");
    assert_eq!(started.elapsed(), IDLE);

    let silent = stream::pending::<Result<Frame<Bytes>, Infallible>>().boxed();
    assert!(begun(response(silent), IDLE, route).await.is_none());
}

#[tokio::test]
async fn only_an_answer_its_engine_left_unfinished_counts_against_the_engine() {
    let piece = "data: {\"choices\": [{\"delta\": {\"content\": \"a\"}}]}\n\n";
    let error = "data: {\"error\": {\"type\": \"server_error\"}}\n\n";
    for (sent, breaks, cut) in [
        (piece, true, true),
        (piece, false, true),
        ("data: [DONE]\n\n", true, false),
        ("data: [DONE]\n\n", false, false),
        (error, true, false),
    ] {
        let mut frames = vec![Ok(Frame::data(Bytes::from_static(sent.as_bytes())))];
        if breaks {
            frames.push(Err("reset"));
        }
        let cuts = Arc::new(StdMutex::new(Vec::new()));
        let seen = Arc::clone(&cuts);
        let end: End = Box::new(move |ended| {
            seen.lock().unwrap().push(ended.cut);
            Ok(())
        });
        let inner = StreamBody::new(stream::iter(frames));
        let mut body =
            Passed::new(inner, IDLE, None, Some(end)).events("Qwen3-0.6B".to_owned(), Namespaced::default(), false);
        while let Some(Ok(_)) = body.frame().await {}
        drop(body);
        assert_eq!(*cuts.lock().unwrap(), [cut], "{sent} {breaks}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_begins_at_its_first_closed_event_or_once_its_json_is_whole() {
    let event = "data: {}\n\n";
    let lost = r#"{"error": {"type": "backend_error"}}"#;
    let refused = r#"{"error": {"type": "invalid_request_error"}}"#;
    let (lost_event, refused_event) = (format!("data: {lost}\n\n"), format!("data: {refused}\n\n"));
    for (media, status, pieces, breaks, passes) in [
        ("text/event-stream", 200, &["data: {}\n"][..], true, false),
        ("text/event-stream", 200, &["data: {}\r\n"], true, false),
        ("text/event-stream", 200, &["data: {}\r", "\n", "\r\n"], true, true),
        ("text/event-stream", 200, &["data: {}\r\r"], true, true),
        ("text/event-stream", 200, &[event], true, true),
        ("Text/Event-Stream", 200, &[": ping\n\n"], true, false),
        ("application/json", 200, &["{\"a\":", "1}"], false, true),
        ("application/json", 200, &["{\"a\":"], true, false),
        ("application/json", 200, &["{\"a\":"], false, false),
        ("Application/JSON; charset=utf-8", 200, &["{"], true, false),
        ("application/json", 500, &[lost], false, false),
        ("application/json", 400, &[refused], false, true),
        ("text/event-stream", 500, &[lost_event.as_str()], false, false),
        ("text/event-stream", 400, &[refused_event.as_str()], false, true),
        ("text/event-stream", 500, &[], false, true),
        ("audio/wav", 200, &["RIFF"], true, true),
    ] {
        let mut frames: Vec<_> = pieces
            .iter()
            .map(|p| Ok(Frame::data(Bytes::copy_from_slice(p.as_bytes()))))
            .collect();
        if breaks {
            frames.push(Err("reset"));
        }
        let response = Response::builder()
            .status(status)
            .header(CONTENT_TYPE, media)
            .body(StreamBody::new(stream::iter(frames)))
            .unwrap();
        let answer = begun(response, IDLE, Route::ChatCompletions).await;
        assert_eq!(answer.is_some(), passes, "{media} {status} {pieces:?}");
        if let Some(answer) = answer.filter(|_| !breaks) {
            let given = answer.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(given, pieces.concat(), "nothing is lost");
        }
    }
}
