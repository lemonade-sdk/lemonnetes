//! A request sent on to its engine, and its answer brought back as its client asked for it.

use std::sync::Arc;

use bytes::Bytes;
use control::{Answer, Control, KeyHash, Name};
use http::header::{ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use http::{HeaderValue, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use tokio::time::Instant;

use crate::admit::Dispatched;
use crate::budget::{MAX_BODY, Received};
use crate::fields::{self, Route};
use crate::refusal::Refusal;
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
    /// Ends the request as refused for `refusal`'s code, and gives back the refusal, audited.
    pub(crate) fn refuse(mut self, refusal: Refusal) -> Refusal {
        self.open = false;
        if let Err(reply) = self
            .control
            .refuse_request(&self.key, self.request, refusal.code)
        {
            tracing::debug!(code = ?reply.code, "a refused request was already ended");
        }
        refusal.audited()
    }

    /// Ends the request as failed, with the kind of `error` its engine reported, if it reported one.
    fn fail(mut self, error: Option<&str>) {
        self.open = false;
        if let Err(reply) = self.control.fail_request(&self.key, self.request, error) {
            tracing::debug!(code = ?reply.code, "a failed request was already ended");
        }
    }

    /// Ends the request, whose `answer` is sent or held, and refuses if its session may no longer
    /// use what it ran on.
    fn complete(mut self, answer: Answer) -> Result<(), Refusal> {
        self.open = false;
        self.control
            .complete_request(&self.key, self.request, answer)
            .map_err(Refusal::from)
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.open
            && let Err(reply) = self.control.fail_request(&self.key, self.request, None)
        {
            tracing::debug!(code = ?reply.code, "a failed request was already ended");
        }
    }
}

impl Gateway {
    /// Sends the request to its engine, and counts each answer it gives; a refusal it returns is
    /// counted by `handle`.
    pub(crate) async fn forward<B>(
        &self,
        route: Route,
        key: KeyHash,
        user: &str,
        tags: &str,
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
        } = self.read(user, request, MAX_BODY).await?;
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
        })?;
        let mut opened = self.open_held(&key, &model).await?;
        let guard = Opened {
            control: self.control.clone(),
            key,
            request: opened.request,
            open: true,
        };
        let Dispatched {
            guard,
            engine,
            place: admitted,
            slot: running,
        } = self
            .dispatched(&key, &model, tags, held, &mut opened, guard)
            .await?;
        self.remember(opened.session, engine.deployment.clone());
        let named = format!("user.{}", engine.deployment);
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
        for permit in [&mut budget.0, &mut budget.1] {
            drop(permit.split(permit.num_permits().saturating_sub(sent.capacity())));
        }
        let sent = Bytes::from(sent);
        let upstream = Request::post(format!("http://{}{}", engine.endpoint, route.path()))
            .header(
                AUTHORIZATION,
                format!("Bearer {}", self.config.lemonade_key),
            )
            .header(CONTENT_TYPE, sent_type)
            .header(ACCEPT, accept.unwrap_or(HeaderValue::from_static("*/*")))
            .body(
                Full::new(sent)
                    .map_frame(move |frame| {
                        // The budget comes back once the body is sent and dropped.
                        let _ = &budget;
                        frame
                    })
                    .boxed(),
            )
            .map_err(|_| Refusal::not_ready().audited())?;
        let unreachable = |code, message: &str| {
            tracing::warn!(
                deployment = engine.deployment,
                code,
                "an engine didn't answer"
            );
            Refusal::new(StatusCode::BAD_GATEWAY, code, message).audited()
        };
        let response =
            match tokio::time::timeout(self.config.headers_timeout, self.client.request(upstream))
                .await
            {
                Ok(Ok(response)) => response,
                Ok(Err(_)) => {
                    return Err(unreachable(
                        "engine_unreachable",
                        "the model's engine didn't answer",
                    ));
                }
                Err(_) => {
                    return Err(unreachable(
                        "engine_timeout",
                        "the model's engine didn't answer in time",
                    ));
                }
            };
        let (parts, incoming) = response.into_parts();
        if matches!(
            parts.status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ) {
            tracing::warn!(deployment = engine.deployment, status = %parts.status, "Lemonade refused the gateway's request");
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
            tracing::warn!(deployment = engine.deployment, status = %parts.status, media, "Lemonade answered a failure with no JSON body");
            // An engine's failure, not a decision: the request ends as failed.
            return Err(Refusal::new(
                parts.status,
                "engine_error",
                format!(
                    "the model's engine failed with {} and gave no reason; l8s logs shows why",
                    parts.status.as_u16()
                ),
            )
            .audited());
        }
        // Only JSON names a model, so only JSON is read whole: audio, or a plain-text transcript,
        // goes on byte for byte as it comes, however long.
        let mut out = if streamed || !media.starts_with("application/json") {
            let metrics = Arc::clone(&self.metrics);
            let tags = tags.to_owned();
            let held = (admitted, running);
            let end = move |ended: Ended| {
                metrics.duration(route.as_str(), arrived.elapsed());
                if let Some(first) = ended.first_output.filter(|_| succeeded) {
                    metrics.first_token(agent, first - arrived);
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
                        Err(refusal) => {
                            tracing::debug!(
                                code = refusal.code,
                                "an answer ended after its request no longer passed"
                            );
                            (refusal.code, Err(refusal.code))
                        }
                    },
                };
                metrics.request(route.as_str(), &tags, outcome);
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
                Response::new(pumped(body, held))
            } else {
                let end: End = Box::new(move |ended| end(ended).map_err(BoxError::from));
                let body = Passed::new(incoming, self.config.idle_timeout, None, Some(end));
                Response::new(pumped(body, held))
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
            drop((admitted, running));
            // Nothing is sent yet, so an answer whose request no longer passes is withheld.
            if succeeded {
                guard.complete(Answer::Held)?;
            }
            let outcome = if succeeded { "ok" } else { "engine_error" };
            self.metrics.request(route.as_str(), tags, outcome);
            self.metrics.duration(route.as_str(), arrived.elapsed());
            Response::new(Full::new(answer).map_err(|never| match never {}).boxed())
        };
        *out.status_mut() = parts.status;
        for name in [CONTENT_TYPE, CACHE_CONTROL] {
            if let Some(value) = parts.headers.get(&name) {
                out.headers_mut().insert(name, value.clone());
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
