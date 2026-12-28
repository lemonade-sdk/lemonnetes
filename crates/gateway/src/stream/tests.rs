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
async fn an_empty_answer_is_not_whole() {
    let (mut body, ends) = tracked(Empty::<Bytes>::new());
    assert!(!http_body::Body::is_end_stream(&body));
    assert!(matches!(body.frame().await, Some(Err(_))));
    assert_eq!(*ends.lock().unwrap(), [false]);
}

#[tokio::test]
async fn an_answer_that_ends_without_saying_so_ahead_is_whole_at_its_end() {
    let frames = stream::iter(
        [&b"data: {\"n\": 1}\n\n"[..], b"data: [DONE]\n\n"]
            .map(|text| Ok::<_, Infallible>(Frame::data(Bytes::from_static(text)))),
    );
    let (mut body, ends) = tracked(StreamBody::new(frames));
    assert!(matches!(body.frame().await, Some(Ok(_))));
    assert!(matches!(body.frame().await, Some(Ok(_))));
    assert!(ends.lock().unwrap().is_empty());
    assert!(body.frame().await.is_none());
    assert_eq!(*ends.lock().unwrap(), [true]);
}

#[tokio::test]
async fn an_answer_is_whole_only_if_its_last_event_ends_it_and_cut_unless_one_ends_it_or_reports_an_error()
 {
    let message_start = r#"event: message_start
data: {"type":"message_start","message":{"content":[]}}

"#;
    // By its frames: whether the answer is whole, and whether its client sees it cut.
    for (frames, whole, cut) in [
        (vec!["data: {}\n\n", "data: [DO", "NE]\n\n"], true, false),
        (vec!["data: [DONE]\r\n\r\n: ping\n\n"], true, false),
        (
            vec![
                message_start,
                "event: message_st",
                "op\ndata: {\"type\":\"message_stop\"}\n\n",
            ],
            true,
            false,
        ),
        (vec!["data: {}\n\n"], false, true),
        (
            vec!["data: {\"error\":{\"message\":\"failed\"}}\n\n"],
            false,
            false,
        ),
        (
            vec![
                message_start,
                "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\"}}\n\n",
            ],
            false,
            false,
        ),
        (
            vec!["data: {\"error\":{\"message\":\"failed\"}}\n\ndata: {}\n\n"],
            false,
            true,
        ),
        (vec!["data: [DONE]\n\ndata: {}\n\n"], false, true),
        (vec!["data: [DONE]\n\ndata: {}\n"], true, false),
        (vec!["data: {}\n\ndata: [DONE]\n"], false, true),
        (vec!["event: response.completed\ndata: {}\n\n"], true, false),
        (
            vec!["event: response.incomplete\ndata: {}\n\n"],
            true,
            false,
        ),
        (
            vec!["event: response.output_text.delta\ndata: {}\n\n"],
            false,
            true,
        ),
    ] {
        let stream = stream::iter(
            frames
                .clone()
                .into_iter()
                .map(|text| Ok::<_, Infallible>(Frame::data(Bytes::from(text)))),
        );
        let (body, ends) = tracked(StreamBody::new(stream));
        assert_eq!(body.collect().await.is_err(), cut, "{frames:?}");
        assert_eq!(*ends.lock().unwrap(), [whole], "{frames:?}");
    }
}

#[tokio::test]
async fn each_streamed_line_goes_on_once_whole_with_the_clients_model_and_all_else_as_it_came() {
    for (frames, out, whole) in [
        (
            vec![
                "data: {\"model\":\"user.",
                "engine-finance\",\"choices\":[]}\r\n",
                "\r\n: ping\n\ndata: [DO",
                "NE]\n\n",
            ],
            vec![
                "data: {\"model\":\"Qwen3-0.6B\",\"choices\":[]}\r\n",
                "\r\n: ping\n\n",
                "data: [DONE]\n\n",
            ],
            true,
        ),
        (
            vec!["data:{\"model\":\"user.engine-finance\"}\n\ndata:{\"choi"],
            vec!["data:{\"model\":\"Qwen3-0.6B\"}\n\n"],
            false,
        ),
        (
            vec!["data: {\"model\":\"user.engine-finance\"}"],
            vec!["data: {\"model\":\"Qwen3-0.6B\"}"],
            false,
        ),
    ] {
        let stream = stream::iter(
            frames
                .clone()
                .into_iter()
                .map(|text| Ok::<_, Infallible>(Frame::data(Bytes::from(text)))),
        );
        let (mut body, ends) = tracked(StreamBody::new(stream));
        let mut received = Vec::new();
        let mut cut = false;
        while let Some(frame) = body.frame().await {
            let Ok(frame) = frame else {
                cut = true;
                break;
            };
            received.push(String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap());
        }
        assert_eq!(received, out, "{frames:?}");
        assert_eq!(cut, !whole, "{frames:?}");
        assert_eq!(*ends.lock().unwrap(), [whole], "{frames:?}");
    }
    let long = Bytes::from(vec![b'x'; MAX_ANSWER + 1]);
    let (mut body, ends) = tracked(StreamBody::new(stream::iter([Ok::<_, Infallible>(
        Frame::data(long),
    )])));
    assert!(matches!(body.frame().await, Some(Err(_))));
    assert_eq!(*ends.lock().unwrap(), [false]);
}

#[test]
fn a_carriage_return_ends_a_streamed_line_as_a_line_feed_does() {
    for (chunks, out) in [
        (
            vec![
                "data: {\"model\":\"user.engine-finance\",\"usage\":{\"prompt_tokens\":3}}\rdata: [DONE]\r\r",
            ],
            "data: {\"model\":\"Qwen3-0.6B\",\"usage\":{\"prompt_tokens\":3}}\rdata: [DONE]\r\r",
        ),
        (
            vec![
                "data: {\"model\":\"user.engine-finance\",\"usage\":{\"prompt_tokens\":3}}\r",
                "\ndata: [DONE]\r",
                "\n\r",
                "\n",
            ],
            "data: {\"model\":\"Qwen3-0.6B\",\"usage\":{\"prompt_tokens\":3}}\r\ndata: [DONE]\r\n\r\n",
        ),
    ] {
        let mut events = Events::new("Qwen3-0.6B".to_owned());
        let mut passed = Vec::new();
        for chunk in &chunks {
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
async fn a_pumped_answer_ends_with_its_engine_though_its_client_has_read_none_of_it() {
    let (body, ends) = tracked(Full::new(Bytes::from_static(
        b"data: {\"n\": 1}\n\ndata: [DONE]\n\n",
    )));
    let unread = pumped(body, ());
    assert_eq!(ended(&ends).await, [true], "ended, with nothing read");
    let read = unread.collect().await.unwrap().to_bytes();
    assert_eq!(
        read,
        Bytes::from_static(b"data: {\"n\": 1}\n\ndata: [DONE]\n\n")
    );
}

#[tokio::test]
async fn a_pumped_piece_holds_no_more_memory_than_its_length_though_its_event_shrank() {
    let mut event = br#"data: {"choices": [], "timings": {"x": ""#.to_vec();
    event.resize(event.len() + (4 << 20), b'a');
    event.extend_from_slice(b"\"}}\n\n");
    let (body, _ends) = tracked(Full::new(Bytes::from(event)));
    let mut unread = pumped(body, ());
    let data = unread.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(data, Bytes::from_static(b"data: {\"choices\":[]}\n\n"));
    let held = data.try_into_mut().unwrap().capacity();
    assert_eq!(held, 22, "a piece of 22 bytes holds {held}");
}

#[tokio::test]
async fn a_pumped_answer_longer_than_the_tail_ends_only_as_its_client_reads_it() {
    let line = |fill: u8| {
        let mut event = b"data: {\"x\": \"".to_vec();
        event.resize(TAIL, fill);
        event.extend_from_slice(b"\"}\n\n");
        Ok::<_, Infallible>(Frame::data(Bytes::from(event)))
    };
    let done = Ok(Frame::data(Bytes::from_static(b"data: [DONE]\n\n")));
    let (body, ends) = tracked(StreamBody::new(stream::iter([
        line(b'a'),
        line(b'b'),
        done,
    ])));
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

#[tokio::test]
async fn an_answer_cut_by_an_error_is_not_whole() {
    let frames = stream::iter([Err::<Frame<Bytes>, BoxError>("connection reset".into())]);
    let (mut body, ends) = tracked(StreamBody::new(frames));
    assert!(matches!(body.frame().await, Some(Err(_))));
    drop(body);
    assert_eq!(*ends.lock().unwrap(), [false]);
}

#[tokio::test(start_paused = true)]
async fn a_messages_stream_gets_pings_while_its_engine_is_silent_between_events() {
    let start = "event: message_start\ndata: {\"type\":\"message_start\"}\n\n";
    let frames = stream::once(async move {
        tokio::time::sleep(Duration::from_millis(3500)).await;
        Ok::<_, Infallible>(Frame::data(Bytes::from(start)))
    })
    .chain(stream::iter([Ok(Frame::data(Bytes::from_static(
        b"event: content_block_delta\n",
    )))]))
    .chain(stream::once(async {
        tokio::time::sleep(Duration::from_millis(2500)).await;
        Ok(Frame::data(Bytes::from_static(
            b"data: {}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        )))
    }));
    let (mut body, ends) = streamed(StreamBody::new(Box::pin(frames)), IDLE, true);
    let mut received = Vec::new();
    while let Some(frame) = body.frame().await {
        let data = frame.unwrap().into_data().unwrap();
        received.push(if data.as_ref() == PING {
            "ping"
        } else {
            "engine"
        });
    }
    assert_eq!(
        received,
        ["ping", "ping", "ping", "engine", "engine", "engine"],
        "pings while silent before the first event, and none inside one"
    );
    assert_eq!(*ends.lock().unwrap(), [true]);
}

#[tokio::test(start_paused = true)]
async fn a_messages_stream_of_carriage_returns_gets_pings_between_events_and_none_inside_one() {
    // A whole event ended by carriage returns alone, then silence; and an event whose last
    // carriage return and line feed come apart, with the silence between them.
    for (first, rest, pings) in [
        (
            "event: message_start\rdata: {}\r\r",
            "event: message_stop\rdata: {\"type\":\"message_stop\"}\r\r",
            2,
        ),
        (
            "event: message_start\ndata: {}\r",
            "\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            0,
        ),
    ] {
        let frames = stream::iter([Ok::<_, Infallible>(Frame::data(Bytes::from_static(
            first.as_bytes(),
        )))])
        .chain(stream::once(async move {
            tokio::time::sleep(Duration::from_millis(2500)).await;
            Ok(Frame::data(Bytes::from_static(rest.as_bytes())))
        }));
        let (mut body, ends) = streamed(StreamBody::new(Box::pin(frames)), IDLE, true);
        let (mut pinged, mut engine) = (0, Vec::new());
        while let Some(frame) = body.frame().await {
            let data = frame.unwrap().into_data().unwrap();
            if data.as_ref() == PING {
                pinged += 1;
            } else {
                engine.extend_from_slice(&data);
            }
        }
        assert_eq!(pinged, pings, "{first:?}");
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
            [early, ": ping\n\n"]
                .map(|text| Ok::<_, Infallible>(Frame::data(Bytes::from_static(text.as_bytes())))),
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
        let mut body = Passed::new(StreamBody::new(Box::pin(frames)), IDLE, None, Some(end))
            .events("Qwen3-0.6B".to_owned(), true);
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
async fn an_engine_silent_for_the_idle_timeout_ends_its_answer_as_not_whole() {
    let first = Ok::<_, Infallible>(Frame::data(Bytes::from_static(b": ping\n\n")));
    let frames = stream::iter([first]).chain(stream::pending());
    let (mut body, ends) = tracked(StreamBody::new(frames));
    assert!(matches!(body.frame().await, Some(Ok(_))));
    let started = Instant::now();
    assert!(matches!(body.frame().await, Some(Err(_))));
    assert_eq!(started.elapsed(), IDLE);
    assert_eq!(*ends.lock().unwrap(), [false]);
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

    let first = Ok::<_, Infallible>(Frame::data(Bytes::from_static(b"RIFF")));
    let frames = stream::iter([first]).chain(stream::pending());
    let (mut body, ends) = passed(StreamBody::new(frames), false);
    assert!(matches!(body.frame().await, Some(Ok(_))));
    let started = Instant::now();
    assert!(matches!(body.frame().await, Some(Err(_))));
    assert_eq!(started.elapsed(), IDLE);
    assert_eq!(*ends.lock().unwrap(), [false]);
}

#[tokio::test]
async fn a_passed_answer_refused_at_its_end_ends_with_an_error_in_place_of_its_last_frame() {
    let (mut body, ends) = passed(Full::new(Bytes::from_static(b"RIFF")), true);
    assert!(matches!(body.frame().await, Some(Err(_))));
    assert_eq!(*ends.lock().unwrap(), [true]);
    let frames = stream::iter([Ok::<_, Infallible>(Frame::data(Bytes::from_static(
        b"RIFF",
    )))]);
    let (mut body, ends) = passed(StreamBody::new(frames), true);
    assert!(matches!(body.frame().await, Some(Ok(_))));
    assert!(matches!(body.frame().await, Some(Err(_))));
    assert_eq!(*ends.lock().unwrap(), [true]);
    let (body, ends) = passed(Empty::<Bytes>::new(), false);
    drop(body);
    assert_eq!(*ends.lock().unwrap(), [false], "a client gone first");
}
