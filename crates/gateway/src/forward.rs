//! A request sent on to its engine, and its answer brought back as its client asked for it.

use std::convert::Infallible;
use std::sync::Arc;

use bytes::Bytes;
use control::{Answer, Control, KeyHash, Name, TraceId};
use http::header::{ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE};
use http::{HeaderValue, Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited};
use tokio::time::Instant;
use tokio::time::error::Elapsed;

use crate::admit::{Caller, Dispatched};
use crate::budget::{MAX_BODY, Received, holding};
use crate::fields::{self, Route};
use crate::queue::Slot;
use crate::refusal::Refusal;
use crate::routes::CLASS;
use crate::stream::{End, Ended, Passed, pumped};
use crate::{Body, BoxError, Gateway, MAX_ANSWER};

/// Room in a request's charge for what `fields::for_engine` adds once its engine is known:
/// `chat_template_kwargs` and a model card's five sampling numbers, under 300 bytes.
pub(crate) const THINKING_ROOM: usize = 512;

/// Room in a request's charge for its engine's name in Lemonade, `user.` and a Kubernetes name of
/// at most 253 bytes.
pub(crate) const NAME_ROOM: usize = 258;

/// A request control has opened. Dropped before `complete`, it fails: a request whose client
/// went away, or that the gateway gave up on, still ends once.
pub(crate) struct Opened {
    pub(crate) control: Control,
    pub(crate) key: KeyHash,
    pub(crate) request: u64,
    pub(crate) open: bool,
}

impl Opened {
    pub(crate) fn refuse(mut self, refusal: Refusal) -> Refusal {
        self.open = false;
        _ = self
            .control
            .refuse_request(&self.key, self.request, refusal.code);
        refusal.audited()
    }

    fn fail(mut self, error: Option<&str>) {
        self.open = false;
        _ = self.control.fail_request(&self.key, self.request, error);
    }

    /// Refuses if the request's session may no longer use what it ran on.
    fn complete(mut self, answer: Answer) -> Result<(), Refusal> {
        self.open = false;
        self.control
            .complete_request(&self.key, self.request, answer)
            .map_err(Refusal::from)
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.open {
            _ = self.control.fail_request(&self.key, self.request, None);
        }
    }
}

impl Gateway {
    /// A refusal it returns is counted by `handle`.
    pub(crate) async fn forward<B>(
        &self,
        route: Route,
        key: KeyHash,
        trace_id: TraceId,
        caller: Caller<'_>,
        arrived: Instant,
        request: Request<B>,
    ) -> Result<Response<Body>, Refusal>
    where
        B: http_body::Body<Data = Bytes>,
        B::Error: Into<BoxError>,
    {
        let Received {
            accept,
            content_type,
            mut budget,
            body,
        } = self.read(caller.user, request, MAX_BODY).await?;
        let thinks = matches!(route, Route::ChatCompletions | Route::Responses);
        // A form moves in, so only its parts stay held, and its body is built once its engine is
        // known. A JSON body is checked in place, then built now, so one padded with whitespace
        // holds only what goes on while it waits; its engine's name and sampling go in once the
        // engine is known, which may not be the one it first waits for.
        let (requested, agent, sent_type, form, compact) = if route == Route::Transcriptions {
            let content_type = content_type.as_ref().and_then(|v| v.to_str().ok());
            let checked = fields::check_form(route, content_type, body).await?;
            let found = (checked.model.clone(), checked.tools, checked.content_type());
            (found.0, found.1, found.2, Some(checked), Vec::new())
        } else {
            let json = body;
            let checked = fields::check(route, &json)?;
            let compact = checked.body_for("");
            (
                checked.model.clone(),
                checked.tools,
                checked.content_type(),
                None,
                compact,
            )
        };
        // What it holds is its allocation, which may be more than its length, with room for a
        // name and a model card's sampling, as a charge can't grow while it waits.
        let held = if form.is_some() {
            budget.0.num_permits()
        } else {
            compact.capacity() + NAME_ROOM + if thinks { THINKING_ROOM } else { 0 }
        };
        for permit in [&mut budget.0, &mut budget.1] {
            drop(permit.split(permit.num_permits().saturating_sub(held)));
        }
        let model = Name::new(requested.as_str()).map_err(|_| {
            Refusal::new(
                StatusCode::BAD_REQUEST,
                "invalid_model",
                "the model name isn't valid",
            )
            .param("model")
        })?;
        let mut opened = self
            .open_held(&key, trace_id, &model, route.path(), caller.class)
            .await?;
        let guard = Opened {
            control: self.control.clone(),
            key,
            request: opened.request,
            open: true,
        };
        let Dispatched {
            guard,
            engine,
            slot,
        } = self
            .dispatched(&key, &model, &caller, held, &mut opened, guard)
            .await?;
        self.remember(opened.session, engine.deployment.clone());
        // A replica serves the model by its own name; a Lemonade engine, by the engine's.
        let named = if engine.replica {
            engine.model.clone()
        } else {
            format!("user.{}", engine.deployment)
        };
        let sent = match form {
            Some(checked) => checked.body_for(&named),
            None => fields::for_engine(
                route,
                &compact,
                &named,
                engine.thinking.as_ref().filter(|_| thinks),
            )
            .ok_or_else(|| {
                Refusal::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "the gateway couldn't read the body it built",
                )
                .audited()
            })?,
        };
        drop(compact);
        let size = sent.capacity();
        let length = sent.len();
        let sent = holding(Bytes::from(sent), budget, size);
        let mut upstream = Request::post(format!("http://{}{}", engine.endpoint, route.path()));
        if let Some(key) = self
            .config
            .lemonade_key
            .as_ref()
            .filter(|_| !engine.replica)
        {
            upstream = upstream.header(AUTHORIZATION, format!("Bearer {key}"));
        }
        let upstream = upstream
            .header(CONTENT_TYPE, sent_type)
            .header(CONTENT_LENGTH, length)
            .header(ACCEPT, accept.unwrap_or(HeaderValue::from_static("*/*")))
            .body(sent)
            .map_err(|_| Refusal::not_ready().audited())?;
        let unreachable = |code, message: &str| {
            tracing::warn!(
                deployment = engine.deployment,
                code,
                "an engine didn't answer"
            );
            Refusal::new(StatusCode::BAD_GATEWAY, code, message).audited()
        };
        let (response, slot) = match self.exchanged(engine.replica, upstream, slot).await {
            Ok(answered) => answered,
            Err(None) => {
                return Err(unreachable(
                    "engine_unreachable",
                    "the model's engine didn't answer",
                ));
            }
            Err(Some(_)) => {
                return Err(Refusal {
                    status: StatusCode::GATEWAY_TIMEOUT,
                    ..unreachable("engine_timeout", "the model's engine didn't answer in time")
                });
            }
        };
        let (parts, incoming) = response.into_parts();
        if matches!(
            parts.status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ) {
            tracing::warn!(deployment = engine.deployment, status = %parts.status, "the engine refused the gateway's request");
            return Err(Refusal::new(
                StatusCode::BAD_GATEWAY,
                "engine_misconfigured",
                "the model's engine refused the gateway; an operator needs to check it",
            )
            .audited());
        }
        let succeeded = parts.status.is_success();
        let media = parts
            .headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let streamed = media.starts_with("text/event-stream");
        // A failure whose body says nothing a client can show, as an empty one, gets the gateway's own.
        if !succeeded && !streamed && !media.starts_with("application/json") {
            tracing::warn!(deployment = engine.deployment, status = %parts.status, media, "the engine answered a failure with no JSON body");
            // An engine's failure, not a decision: the request ends as failed.
            return Err(Refusal::new(
                parts.status,
                "engine_error",
                format!(
                    "the model's engine failed with {} and gave no reason; {} shows why",
                    parts.status.as_u16(),
                    if engine.replica {
                        "l8s logs replica"
                    } else {
                        "l8s logs"
                    }
                ),
            )
            .audited());
        }
        // Only JSON names a model, so only JSON is read whole: audio, or a plain-text transcript,
        // goes on byte for byte as it comes, however long.
        let mut out = if streamed || !media.starts_with("application/json") {
            let metrics = Arc::clone(&self.metrics);
            let tags = caller.tags.to_owned();
            let end = move |ended: Ended| {
                metrics.duration(route.as_str(), arrived.elapsed(), trace_id);
                if let Some(first) = ended.first_output.filter(|_| succeeded) {
                    metrics.first_token(agent, first - arrived, trace_id);
                }
                let (outcome, passed) = match (succeeded, ended.whole) {
                    (false, _) => {
                        guard.fail(ended.error.as_deref());
                        ("engine_error", Ok(()))
                    }
                    (true, false) => {
                        guard.fail(ended.error.as_deref());
                        let outcome = if ended.error.is_some() {
                            "engine_error"
                        } else {
                            "cut"
                        };
                        (outcome, Ok(()))
                    }
                    (true, true) => match guard.complete(Answer::Sent) {
                        Ok(()) => ("ok", Ok(())),
                        Err(refusal) => (refusal.code, Err(refusal.code)),
                    },
                };
                metrics.request(route.as_str(), &tags, outcome, parts.status);
                passed
            };
            if streamed {
                let (silence, pings) = if route == Route::Messages {
                    (
                        self.config.idle_timeout.max(self.config.headers_timeout),
                        true,
                    )
                } else {
                    (self.config.idle_timeout, false)
                };
                // Sent already, so an answer whose request no longer passes is only counted.
                let end: End = Box::new(move |ended| {
                    _ = end(ended);
                    Ok(())
                });
                let body = Passed::new(incoming, silence, None, Some(end)).events(requested, pings);
                Response::new(pumped(body, slot))
            } else {
                let end: End = Box::new(move |ended| end(ended).map_err(BoxError::from));
                let body = Passed::new(incoming, self.config.idle_timeout, None, Some(end));
                Response::new(pumped(body, slot))
            }
        } else {
            let answer = Limited::new(
                Passed::new(incoming, self.config.idle_timeout, None, None),
                MAX_ANSWER,
            )
            .collect()
            .await
            .map_err(|_| {
                unreachable(
                    "engine_answer_truncated",
                    "the model's engine stopped before its answer was whole",
                )
            })?
            .to_bytes();
            let answer = match fields::for_client(&answer, &requested) {
                Ok(given) => given.map_or(answer, Bytes::from),
                Err(fields::Unreadable) => {
                    return Err(unreachable(
                        "engine_answer_unreadable",
                        "the model's engine answered with JSON the gateway can't read",
                    ));
                }
            };
            drop(slot);
            // Nothing is sent yet, so an answer whose request no longer passes is withheld.
            if succeeded {
                guard.complete(Answer::Held)?;
            }
            let outcome = if succeeded { "ok" } else { "engine_error" };
            self.metrics
                .request(route.as_str(), caller.tags, outcome, parts.status);
            self.metrics
                .duration(route.as_str(), arrived.elapsed(), trace_id);
            Response::new(Full::new(answer).map_err(|never| match never {}).boxed())
        };
        *out.status_mut() = parts.status;
        for name in [CONTENT_TYPE, CACHE_CONTROL] {
            if let Some(value) = parts.headers.get(&name) {
                out.headers_mut().insert(name, value.clone());
            }
        }
        let served = HeaderValue::from_static(caller.class.as_str());
        out.headers_mut().insert(CLASS, served);
        Ok(out)
    }

    /// The engine's answer to `upstream`, and for a Lemonade engine, its `slot` back; or why there's
    /// none, `Some` after the headers timeout. A replica, such as Plasm's front, can't tell that its
    /// client left and goes on with an answer no one reads, so its exchange runs in a task of its
    /// own, which holds the slot until the answer ends, read or not.
    async fn exchanged(
        &self,
        replica: bool,
        upstream: Request<BoxBody<Bytes, Infallible>>,
        slot: Slot,
    ) -> Result<(Response<BoxBody<Bytes, hyper::Error>>, Option<Slot>), Option<Elapsed>> {
        let asked = self.client.request(upstream);
        if !replica {
            let response = tokio::time::timeout(self.config.headers_timeout, asked)
                .await
                .map_err(Some)?
                .map_err(|_| None)?;
            return Ok((response.map(BodyExt::boxed), Some(slot)));
        }
        let (told, answer) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _slot = slot;
            let (parts, mut incoming) = match asked.await {
                Ok(response) => response.into_parts(),
                Err(error) => return drop(told.send(Err(error))),
            };
            // A replica cancels a stream whose connection closes, but goes on with an answer it isn't streaming.
            let streamed = parts
                .headers
                .get(CONTENT_TYPE)
                .is_some_and(|kind| kind.as_bytes().starts_with(b"text/event-stream"));
            let (frames, mut read) = tokio::sync::mpsc::channel(1);
            let body = http_body_util::StreamBody::new(futures::stream::poll_fn(move |cx| {
                read.poll_recv(cx)
            }));
            drop(told.send(Ok(Response::from_parts(parts, body.boxed()))));
            loop {
                let frame = tokio::select! {
                    frame = incoming.frame() => frame,
                    () = frames.closed(), if streamed => return,
                };
                let Some(frame) = frame else { return };
                let failed = frame.is_err();
                if !frames.is_closed() {
                    drop(frames.send(frame).await);
                }
                if failed {
                    return;
                }
            }
        });
        let response = tokio::time::timeout(self.config.headers_timeout, answer)
            .await
            .map_err(Some)?
            .map_err(|_| None)?
            .map_err(|_| None)?;
        Ok((response, None))
    }
}

#[cfg(test)]
mod tests;
