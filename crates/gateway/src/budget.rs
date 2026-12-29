//! The bytes of request bodies the gateway holds at once, shared so that one person, or one label's
//! queue, can't hold them all.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{ACCEPT, CONTENT_TYPE};
use http::{HeaderValue, Request, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

use crate::refusal::Refusal;
use crate::{BoxError, Gateway, Infallible};

/// The largest request body accepted: prompts are text, and long ones are still well below this.
pub(crate) const MAX_BODY: usize = 16 << 20;

const BODY_TIMEOUT: Duration = Duration::from_secs(30);

/// A quarter, so one person's stalled bodies leave the rest of the body budget to everyone else.
pub(crate) const USER_SHARE: u32 = 4;

pub(crate) const USER_READS: usize = 16;

/// A quarter, so a queue behind one label's busy engines leaves the rest to the other labels.
pub(crate) const WAITING_SHARE: u32 = 4;

/// A person's share of the body budget, and their reads in flight.
pub(crate) type UserShare = (Arc<Semaphore>, Arc<Semaphore>);

/// `budget` holds the person's share and the gateway's until the body is sent.
pub(crate) struct Received {
    pub(crate) accept: Option<HeaderValue>,
    pub(crate) content_type: Option<HeaderValue>,
    pub(crate) budget: (OwnedSemaphorePermit, OwnedSemaphorePermit),
    pub(crate) body: Bytes,
}

/// A request's share of the body budget: its person's, then the gateway's.
pub(crate) type Budget = (OwnedSemaphorePermit, OwnedSemaphorePermit);

/// `body` as it goes on, holding `budget`, shrunk to the body's `size`, until it's sent and dropped.
pub(crate) fn holding(body: Bytes, mut budget: Budget, size: usize) -> BoxBody<Bytes, Infallible> {
    for permit in [&mut budget.0, &mut budget.1] {
        drop(permit.split(permit.num_permits().saturating_sub(size)));
    }
    Full::new(body)
        .map_frame(move |frame| {
            let _ = &budget;
            frame
        })
        .boxed()
}

impl Gateway {
    pub(crate) fn waiting_room(&self, tags: &str, bytes: usize) -> Option<OwnedSemaphorePermit> {
        let size = (self.config.body_budget / WAITING_SHARE).max(1);
        let share = {
            let mut shares = self.waiting_shares.lock();
            shares.retain(|_, share| Arc::strong_count(share) > 1);
            Arc::clone(
                shares
                    .entry(tags.to_owned())
                    .or_insert_with(|| Arc::new(Semaphore::new(size as usize))),
            )
        };
        share
            .try_acquire_many_owned(u32::try_from(bytes).unwrap_or(u32::MAX).min(size))
            .ok()
    }

    pub(crate) async fn read<B>(
        &self,
        user: &str,
        request: Request<B>,
        max: usize,
    ) -> Result<Received, Refusal>
    where
        B: http_body::Body<Data = Bytes>,
        B::Error: Into<BoxError>,
    {
        let too_large = || {
            Refusal::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "the request body is too large or was cut off",
            )
        };
        // hyper refuses a malformed Content-Length, and its body's size hint is the one it gives.
        let declared = http_body::Body::size_hint(request.body()).upper();
        let length = declared
            .map_or(Some(max), |n| usize::try_from(n).ok().filter(|n| *n <= max))
            .ok_or_else(too_large)?;
        let share_size = (self.config.body_budget / USER_SHARE).max(1);
        let (share, reads) = {
            let mut shares = self.user_shares.lock();
            // A person's entry goes once nothing holds or awaits its permits: a request holds its
            // share from before it waits for a read until its body is sent.
            shares.retain(|_, (share, _)| Arc::strong_count(share) > 1);
            shares
                .entry(user.to_owned())
                .or_insert_with(|| {
                    (
                        Arc::new(Semaphore::new(share_size as usize)),
                        Arc::new(Semaphore::new(USER_READS)),
                    )
                })
                .clone()
        };
        let wanted = u32::try_from(length.saturating_mul(2)).unwrap_or(u32::MAX);
        let deadline = Instant::now() + BODY_TIMEOUT;
        let user_busy = || {
            Refusal::new(
                StatusCode::TOO_MANY_REQUESTS,
                "user_bodies_busy",
                "too many of your requests are still uploading, across all your keys; try again shortly",
            )
        };
        let reading = tokio::time::timeout_at(deadline, reads.acquire_owned())
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(user_busy)?;
        let share =
            tokio::time::timeout_at(deadline, share.acquire_many_owned(wanted.min(share_size)))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or_else(user_busy)?;
        let budget = tokio::time::timeout_at(
            deadline,
            self.body_budget
                .clone()
                .acquire_many_owned(wanted.min(self.config.body_budget)),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| {
            Refusal::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "gateway_busy",
                "the gateway is reading too many requests; try again shortly",
            )
        })?;
        let accept = request.headers().get(ACCEPT).cloned();
        let content_type = request.headers().get(CONTENT_TYPE).cloned();
        let collected = tokio::time::timeout(
            BODY_TIMEOUT,
            Limited::new(request.into_body(), max).collect(),
        )
        .await
        .map_err(|_| {
            Refusal::new(
                StatusCode::REQUEST_TIMEOUT,
                "body_timeout",
                "the request body didn't arrive in time",
            )
        })?
        .map_err(|_| too_large())?;
        drop(reading);
        Ok(Received {
            accept,
            content_type,
            budget: (share, budget),
            body: collected.to_bytes(),
        })
    }
}

#[cfg(test)]
mod tests;
