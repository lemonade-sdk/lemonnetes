//! An engine's answer on its way to its client: read as an event stream where it streams, timed for
//! silence, and held at most a tail ahead of a slow client.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{HeaderMap, Response};
use http_body::Frame;
use http_body_util::BodyExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, Sleep};

use crate::fields::{self, Namespaced, Route};
use crate::{Body, BoxError, MAX_ANSWER};

/// The most of an answer the gateway holds for a client reading slower than its engine writes, so
/// the engine's slot frees once the engine is done though its client isn't, on top of hyper's
/// buffer and the socket's.
pub(crate) const TAIL: usize = 256 << 10;

pub(crate) const PING_EVERY: Duration = Duration::from_secs(1);

pub(crate) const PING: &[u8] = b"event: ping\ndata: {\"type\": \"ping\"}\n\n";

/// Told once how an answer ended; an error it gives takes the place of the answer's last frame.
pub(crate) type End = Box<dyn FnOnce(Ended) -> Result<(), BoxError> + Send + Sync>;

pub(crate) struct Ended {
    pub(crate) whole: bool,
    /// Whether the engine stopped short, rather than the client or the gateway.
    pub(crate) cut: bool,
    pub(crate) first_output: Option<Instant>,
    pub(crate) error: Option<String>,
    pub(crate) prompt_cache: Option<fields::PromptCache>,
}

/// Read in a task of its own up to `TAIL` bytes ahead of its client, so it gives back `held`, its
/// engine's slot, when its engine is done rather than when its client is. Each piece goes on in
/// copies of at most `TAIL`, so no more than that, in memory too, waits for the client.
pub(crate) fn pumped<B, H>(mut answer: B, held: H) -> Body
where
    B: http_body::Body<Data = Bytes, Error = BoxError> + Send + Unpin + 'static,
    H: Send + 'static,
{
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let room = Arc::new(Semaphore::new(TAIL));
    tokio::spawn(async move {
        let _held = held;
        loop {
            let frame = tokio::select! {
                frame = answer.frame() => frame,
                () = sender.closed() => return,
            };
            let Some(frame) = frame else {
                return;
            };
            let failed = frame.is_err();
            // Copied one at a time, as each finds room: a slice would keep its whole allocation,
            // which can be far longer than the slice once an event's rewrite has shrunk it.
            let pieces: Box<dyn Iterator<Item = Result<Frame<Bytes>, BoxError>> + Send> =
                match frame.map(Frame::into_data) {
                    Ok(Ok(data)) => Box::new((0..data.len()).step_by(TAIL).map(move |at| {
                        let piece = data.slice(at..data.len().min(at + TAIL));
                        Ok(Frame::data(Bytes::copy_from_slice(&piece)))
                    })),
                    Ok(Err(frame)) => Box::new(std::iter::once(Ok(frame))),
                    Err(error) => Box::new(std::iter::once(Err(error))),
                };
            for piece in pieces {
                let size = piece.as_ref().ok().and_then(Frame::data_ref).map_or(0, Bytes::len);
                let taken = tokio::select! {
                    taken = Arc::clone(&room).acquire_many_owned(u32::try_from(size).unwrap_or(u32::MAX)) => taken,
                    () = sender.closed() => return,
                };
                let Ok(taken) = taken else {
                    return;
                };
                if sender.send((piece, taken)).is_err() {
                    return;
                }
            }
            if failed {
                return;
            }
        }
    });
    http_body_util::StreamBody::new(futures::stream::poll_fn(move |cx| {
        receiver.poll_recv(cx).map(|taken| taken.map(|(frame, _room)| frame))
    }))
    .boxed()
}

/// An engine's answer, with the first piece of its body if that was read ahead.
pub(crate) struct Begun<B> {
    first: Option<Frame<Bytes>>,
    rest: B,
}

impl<B> From<B> for Begun<B> {
    fn from(rest: B) -> Self {
        Self { first: None, rest }
    }
}

impl<B: http_body::Body<Data = Bytes> + Unpin> http_body::Body for Begun<B> {
    type Data = Bytes;
    type Error = B::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, B::Error>>> {
        match self.first.take() {
            Some(first) => Poll::Ready(Some(Ok(first))),
            None => Pin::new(&mut self.rest).poll_frame(cx),
        }
    }

    fn is_end_stream(&self) -> bool {
        self.first.is_none() && self.rest.is_end_stream()
    }
}

/// The kinds of error Lemonade reports once it has lost its engine, as it does for one that died and
/// that it couldn't start again.
const ENGINE_LOST: [&str; 2] = ["model_not_loaded", "backend_error"];

/// Whether an engine that reports an error of `kind` is lost, rather than refusing the request.
pub(crate) fn lost(kind: &str) -> bool {
    ENGINE_LOST.contains(&kind)
}

/// The media type `headers` give their body, in lower case, or nothing.
pub(crate) fn media(headers: &HeaderMap) -> String {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// The data of the first event in `read`, the start of a stream, once a blank line closes it: one
/// left open is discarded, as the event stream format says.
fn first_data(read: &[u8]) -> Option<&[u8]> {
    let mut data = None;
    let mut left = read;
    loop {
        let (line, rest) = left.split_at(left.iter().position(|b| matches!(b, b'\r' | b'\n'))?);
        if line.is_empty() && data.is_some() {
            return data;
        }
        data = data.or(line.strip_prefix(b"data:"));
        left = rest.strip_prefix(b"\r\n").or(rest.get(1..))?;
    }
}

/// `response` once its answer has begun, or `None` if its engine fails or is lost first, or sends
/// nothing for `silence`. JSON begins once it's whole, as none of it goes to a client before. A
/// stream begins at its first event: headers don't say an answer is coming, as llama-server sends
/// them before it reads the prompt, nor do comments, as Lemonade sends one each second until
/// there's an answer. A stream with only comments goes to its client after `silence`, and a
/// Messages one once its client is due a ping.
pub(crate) async fn begun<B>(response: Response<B>, silence: Duration, route: Route) -> Option<Response<Begun<B>>>
where
    B: http_body::Body<Data = Bytes> + Unpin,
{
    let media = media(response.headers());
    let whole = media.starts_with("application/json");
    let streamed = media.starts_with("text/event-stream");
    // A failure's stream may end without an event, and goes to its client unless the engine is lost.
    let failed = !response.status().is_success();
    if !whole && !streamed {
        return Some(response.map(Begun::from));
    }
    let pings = streamed && !failed && route == Route::Messages;
    let within = if pings { PING_EVERY } else { silence };
    let (parts, mut rest) = response.into_parts();
    let mut until = Instant::now() + within;
    let mut read = Vec::new();
    // JSON too long to read whole goes on to be refused.
    while if whole {
        read.len() <= MAX_ANSWER
    } else {
        first_data(&read).is_none() && read.len() < TAIL
    } {
        match tokio::time::timeout_at(until, rest.frame()).await {
            Ok(Some(Ok(frame))) => read.extend_from_slice(&frame.into_data().unwrap_or_default()),
            Ok(None) if whole || failed => break,
            Err(_) if streamed && (pings || !read.is_empty()) => break,
            _ => return None,
        }
        if whole {
            until = Instant::now() + silence;
        }
    }
    // A body closed short of its end can still end cleanly, as one without a length does.
    if whole && read.len() <= MAX_ANSWER && serde_json::from_slice::<serde::de::IgnoredAny>(&read).is_err() {
        return None;
    }
    let answer = if whole { Some(&read[..]) } else { first_data(&read) };
    if answer.and_then(fields::engine_error).is_some_and(|kind| lost(&kind)) {
        return None;
    }
    let first = (!read.is_empty()).then(|| Frame::data(Bytes::from(read)));
    Some(Response::from_parts(parts, Begun { first, rest }))
}

pub struct Events {
    model: String,
    namespaced: Namespaced,
    line: Vec<u8>,
    /// Whether the last line ended at a carriage return, so a line feed next ends it too.
    after_cr: bool,
    /// Whether the event being read ends an answer, once it has a field.
    event: Option<bool>,
    /// Whether the last event closed by its blank line ends an answer; one left open is
    /// discarded, as the event stream format says.
    pub ended: bool,
    pub first_output: Option<Instant>,
    pub error: Option<String>,
    pub prompt_cache: Option<fields::PromptCache>,
}

impl Events {
    pub fn new(model: String, namespaced: Namespaced) -> Self {
        Self {
            model,
            namespaced,
            line: Vec::new(),
            after_cr: false,
            event: None,
            ended: false,
            first_output: None,
            error: None,
            prompt_cache: None,
        }
    }

    /// Refuses a line longer than any answer read whole. A line ends at a carriage return, a line
    /// feed, or both, as the event stream format says.
    pub fn read(&mut self, bytes: &[u8]) -> Result<Vec<u8>, &'static str> {
        let mut out = Vec::with_capacity(self.line.len() + bytes.len());
        for piece in bytes.split_inclusive(|byte| matches!(byte, b'\n' | b'\r')) {
            if std::mem::take(&mut self.after_cr) && piece == b"\n" {
                out.push(b'\n');
                continue;
            }
            self.line.extend_from_slice(piece);
            if self.line.len() > MAX_ANSWER {
                return Err("an engine's line was too long");
            }
            if let Some(&end @ (b'\n' | b'\r')) = piece.last() {
                self.after_cr = end == b'\r';
                self.take(&mut out, true)
                    .map_err(|fields::Unreadable| "an engine's event wasn't JSON the gateway reads")?;
            }
        }
        Ok(out)
    }

    /// Withheld if it can't be read, as clients discard a line left open.
    pub fn rest(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.line.is_empty() {
            _ = self.take(&mut out, false);
        }
        out
    }

    /// A `closed` line, one its line ending ended, also counts toward its event.
    fn take(&mut self, out: &mut Vec<u8>, closed: bool) -> Result<(), fields::Unreadable> {
        let line = std::mem::take(&mut self.line);
        let text = line
            .strip_suffix(b"\n")
            .or_else(|| line.strip_suffix(b"\r"))
            .unwrap_or(&line);
        let (field, value) = text.split_at(text.iter().position(|b| *b == b':').unwrap_or(text.len()));
        let value = value.strip_prefix(b":").unwrap_or(value);
        let value = value.strip_prefix(b" ").unwrap_or(value);
        let reported = if field == b"data" {
            fields::engine_error(value)
        } else {
            None
        };
        if closed && text.is_empty() {
            self.ended = self.event.take().unwrap_or(self.ended);
        } else if closed && !field.is_empty() {
            let ends = (field == b"data" && value == b"[DONE]")
                || reported.is_some()
                || (field == b"event"
                    && matches!(
                        value,
                        b"message_stop" | b"response.completed" | b"response.incomplete" | b"response.failed"
                    ));
            self.event = Some(self.event.unwrap_or(false) || ends);
        }
        if field == b"data" {
            if self.first_output.is_none() && fields::carries_output(value) {
                self.first_output = Some(Instant::now());
            }
            if self.error.is_none() {
                self.error = reported;
            }
            if let Some(counted) = fields::prompt_cache(value) {
                self.prompt_cache = Some(counted);
            }
        }
        let given = if field == b"data" && value != b"[DONE]" {
            fields::for_client(value, &self.model, &self.namespaced)?
        } else {
            None
        };
        match given {
            Some(data) => {
                let (head, _) = text.split_at(text.len() - value.len());
                let (_, ending) = line.split_at(text.len());
                out.extend_from_slice(head);
                out.extend_from_slice(data.as_bytes());
                out.extend_from_slice(ending);
            }
            None => out.extend_from_slice(&line),
        }
        Ok(())
    }
}

/// An event stream that ends without an event that ends an answer ends in an error, so its client
/// sees it cut off.
pub(crate) struct Passed<B> {
    inner: B,
    timeout: Duration,
    silence: Pin<Box<Sleep>>,
    events: Option<Events>,
    ping: Option<Pin<Box<Sleep>>>,
    _held: Option<OwnedSemaphorePermit>,
    end: Option<End>,
}

impl<B> Passed<B> {
    pub(crate) fn new(inner: B, timeout: Duration, held: Option<OwnedSemaphorePermit>, end: Option<End>) -> Self {
        Self {
            inner,
            timeout,
            silence: Box::pin(tokio::time::sleep(timeout)),
            events: None,
            ping: None,
            _held: held,
            end,
        }
    }

    pub(crate) fn events(mut self, model: String, namespaced: Namespaced, pings: bool) -> Self {
        self.events = Some(Events::new(model, namespaced));
        self.ping = pings.then(|| Box::pin(tokio::time::sleep(PING_EVERY)));
        self
    }

    fn settle(&mut self, whole: bool, cut: bool) -> Result<(), BoxError> {
        let Some(end) = self.end.take() else {
            return Ok(());
        };
        let ended = match self.events.as_mut() {
            Some(events) => Ended {
                whole: whole && events.ended && events.error.is_none(),
                cut: cut && !events.ended && events.error.is_none(),
                first_output: events.first_output,
                error: events.error.take(),
                prompt_cache: events.prompt_cache,
            },
            None => Ended {
                whole,
                cut: false,
                first_output: None,
                error: None,
                prompt_cache: None,
            },
        };
        end(ended)
    }
}

impl<B> http_body::Body for Passed<B>
where
    B: http_body::Body<Data = Bytes> + Unpin,
    B::Error: Into<BoxError>,
{
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        loop {
            match Pin::new(&mut self.inner).poll_frame(cx) {
                Poll::Ready(None) => {
                    let settled = self.settle(true, true);
                    let Some(events) = self.events.as_mut() else {
                        return Poll::Ready(settled.err().map(Err));
                    };
                    let rest = events.rest();
                    if !rest.is_empty() {
                        return Poll::Ready(Some(Ok(Frame::data(Bytes::from(rest)))));
                    }
                    return Poll::Ready(
                        (!events.ended).then(|| Err("the engine ended its answer before its last event".into())),
                    );
                }
                Poll::Ready(Some(Ok(frame))) => {
                    let data = match frame.into_data() {
                        Ok(data) => data,
                        Err(frame) => return Poll::Ready(Some(Ok(frame))),
                    };
                    let mut out = match self.events.as_mut().map(|events| events.read(&data)) {
                        None => data,
                        Some(Ok(out)) => Bytes::from(out),
                        Some(Err(why)) => {
                            _ = self.settle(false, false);
                            return Poll::Ready(Some(Err(why.into())));
                        }
                    };
                    // hyper may stop polling once the body says it's at its end, so the last frame counts too.
                    if self.inner.is_end_stream() {
                        let settled = self.settle(true, true);
                        let rest = self.events.as_mut().map_or_default(Events::rest);
                        if !rest.is_empty() {
                            out = [&out[..], &rest].concat().into();
                        }
                        settled?;
                    } else {
                        let deadline = Instant::now() + self.timeout;
                        self.silence.as_mut().reset(deadline);
                    }
                    if let Some(ping) = self.ping.as_mut() {
                        ping.as_mut().reset(Instant::now() + PING_EVERY);
                    }
                    if !out.is_empty() {
                        return Poll::Ready(Some(Ok(Frame::data(out))));
                    }
                }
                Poll::Ready(Some(Err(error))) => {
                    _ = self.settle(false, true);
                    return Poll::Ready(Some(Err(error.into())));
                }
                Poll::Pending => {
                    if self.silence.as_mut().poll(cx).is_ready() {
                        _ = self.settle(false, true);
                        return Poll::Ready(Some(Err("the answer went silent".into())));
                    }
                    let this = &mut *self;
                    if this.end.is_some()
                        && let (Some(ping), Some(events)) = (this.ping.as_mut(), this.events.as_ref())
                        && ping.as_mut().poll(cx).is_ready()
                    {
                        ping.as_mut().reset(Instant::now() + PING_EVERY);
                        // Polled once more, so the next ping wakes this body.
                        _ = ping.as_mut().poll(cx);
                        // Between a carriage return and its line feed, the line has ended, and the line
                        // feed that may follow the ping is a blank line, which dispatches no event.
                        if events.line.is_empty() && events.event.is_none() {
                            return Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(PING)))));
                        }
                    }
                    return Poll::Pending;
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        // An unfinished event stream is polled once more, for its error.
        self.end.is_none() && self.inner.is_end_stream() && self.events.as_ref().is_none_or(|events| events.ended)
    }
}

impl<B> Drop for Passed<B> {
    fn drop(&mut self) {
        _ = self.settle(false, false);
    }
}

#[cfg(test)]
mod tests;
