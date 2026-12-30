//! `POST /sandbox/key`: a warm agent sandbox pod shows its projected `ServiceAccount` token, and
//! once an operator's `SandboxClaim` holds its `Sandbox`, gets a key of the claim's `User`, label,
//! and class, for an hour at most (`control::sandbox`). Control's sweep ends the key once the claim
//! no longer holds the pod as it did.

use std::collections::HashMap;

use control::crd::{Session, User};
use control::issue::{self, Issued};
use control::sandbox::{self, Refused};
use control::{KeyHash, api_failure};
use http::StatusCode;
use k8s_openapi::api::authentication::v1::{TokenReview, TokenReviewSpec};
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::jiff::SignedDuration;
use kube::api::{ApiResource, DynamicObject, ListParams, PostParams};
use kube::core::GroupVersionKind;
use kube::{Api, Client, ResourceExt};
use parking_lot::Mutex;
use tokio::time::Instant;

use crate::refusal::Refusal;

/// How long a sandbox's key works, by the gateway's clock; its pod asks again before then. The sessions policy
/// admits at most an hour past the API server's clock, so this leaves `CLOCK_SKEW_MARGIN` for the two to differ.
const LIFETIME: SignedDuration = SignedDuration::from_secs(POLICY_LIFETIME.as_secs() - CLOCK_SKEW_MARGIN.as_secs());
const POLICY_LIFETIME: SignedDuration = SignedDuration::from_hours(1);
const CLOCK_SKEW_MARGIN: SignedDuration = SignedDuration::from_mins(5);
/// `TokenReview`s the route asks of the API server, for every caller together: a burst, then a few a second, so
/// callers with tokens that aren't any pod's can't load it.
const REVIEW_BURST: f64 = 20.0;
const REVIEWS_PER_SECOND: f64 = 2.0;
/// The longest token reviewed; a projected `ServiceAccount` token is about 1 KiB.
const MAX_TOKEN: usize = 8 << 10;
/// Each pod may ask `BURST` times at once, then once per `EVERY`.
const BURST: f64 = 2.0;
const EVERY: f64 = 30.0;

pub struct SandboxKeys {
    namespace: String,
    /// `system:serviceaccount:NAMESPACE:NAME` of the agent sandboxes' pods.
    account: String,
    reviews: Api<TokenReview>,
    pods: Api<Pod>,
    claims: Api<DynamicObject>,
    users: Api<User>,
    sessions: Api<Session>,
    /// By pod UID: what it may still ask, and when it last asked.
    asked: Mutex<HashMap<String, (f64, Instant)>>,
    review_budget: Reviews,
}

/// The `TokenReview`s left to ask, and when the last was asked.
#[derive(Default)]
struct Reviews(Mutex<Option<(f64, Instant)>>);

impl Reviews {
    /// Whether a review may be asked at `now`.
    fn may_review(&self, now: Instant) -> bool {
        let mut held = self.0.lock();
        let (left, last) = held.get_or_insert((REVIEW_BURST, now));
        *left = (*left + now.duration_since(*last).as_secs_f64() * REVIEWS_PER_SECOND).min(REVIEW_BURST);
        *last = now;
        if *left < 1.0 {
            return false;
        }
        *left -= 1.0;
        true
    }
}

/// Whether `token` has a JWT's shape, three base64url parts, as a projected `ServiceAccount` token does.
fn token_shaped(token: &str) -> bool {
    let parts: Vec<&str> = token.split('.').collect();
    token.len() <= MAX_TOKEN
        && parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

impl SandboxKeys {
    pub fn new(client: Client, namespace: &str, account: String) -> Self {
        let resource = ApiResource::from_gvk(&GroupVersionKind::gvk(
            "extensions.agents.x-k8s.io",
            "v1beta1",
            "SandboxClaim",
        ));
        Self {
            namespace: namespace.to_owned(),
            account,
            reviews: Api::all(client.clone()),
            pods: Api::namespaced(client.clone(), namespace),
            claims: Api::namespaced_with(client.clone(), namespace, &resource),
            users: Api::namespaced(client.clone(), namespace),
            sessions: Api::namespaced(client, namespace),
            asked: Mutex::default(),
            review_budget: Reviews::default(),
        }
    }

    /// Whether the pod with `uid` may ask now, as of `now`.
    fn may_ask(&self, uid: &str, now: Instant) -> bool {
        let mut asked = self.asked.lock();
        let (left, last) = asked.entry(uid.to_owned()).or_insert((BURST, now));
        *left = (*left + now.duration_since(*last).as_secs_f64() / EVERY).min(BURST);
        *last = now;
        if *left < 1.0 {
            return false;
        }
        *left -= 1.0;
        true
    }

    /// The key `token`'s pod may have, or why it may not.
    pub async fn exchange(&self, token: &str) -> Result<Issued, Refusal> {
        // Checked before the API server is asked, and not audited, so callers without a pod's token cost little.
        if !token_shaped(token) {
            return Err(Refusal::new(
                StatusCode::UNAUTHORIZED,
                "sandbox_token_refused",
                "send the pod's projected ServiceAccount token as Authorization: Bearer <token>",
            ));
        }
        if !self.review_budget.may_review(Instant::now()) {
            return Err(Refusal::new(
                StatusCode::TOO_MANY_REQUESTS,
                "sandbox_key_rate",
                "the gateway reviews a few sandbox tokens a second; ask again shortly",
            ));
        }
        let review = TokenReview {
            spec: TokenReviewSpec {
                token: token.to_owned(),
                audiences: Some(vec![sandbox::AUDIENCE.to_owned()]),
            },
            ..TokenReview::default()
        };
        let reviewed = self
            .reviews
            .create(&PostParams::default(), &review)
            .await
            .map_err(|e| unavailable(&e, "reviewing the token"))?;
        let status = reviewed.status.unwrap_or_default();
        let bound = sandbox::admit(&status, &self.account).map_err(|refused| Self::refused(&refused, None))?;
        if !self.may_ask(&bound.uid, Instant::now()) {
            return Err(audited(
                Refusal::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "sandbox_key_rate",
                    "a pod asks for its key at most twice a minute",
                ),
                Some(&bound.pod),
            ));
        }
        let pod = self
            .pods
            .get(&bound.pod)
            .await
            .map_err(|e| unavailable(&e, "reading the pod"))?;
        let claims = self
            .claims
            .list(&ListParams::default())
            .await
            .map_err(|e| unavailable(&e, "listing the claims"))?;
        let users = self
            .users
            .list(&ListParams::default())
            .await
            .map_err(|e| unavailable(&e, "listing the users"))?;
        let clearance_of = |name: &str| {
            users
                .items
                .iter()
                .find(|u| u.name_any() == name)
                .map(|u| u.spec.clearance.clone())
        };
        let claimed = sandbox::claimed(&pod, &bound, &claims.items, clearance_of)
            .map_err(|refused| Self::refused(&refused, Some(&bound.pod)))?;
        let (user, label, class) = (claimed.user.clone(), claimed.label.join(","), claimed.class);
        let issued = issue::issue(
            &self.users,
            &self.sessions,
            &claimed.user,
            claimed.label,
            claimed.class,
            LIFETIME,
            claimed.annotations,
            false,
        )
        .await
        .map_err(|refused| match refused {
            issue::Refused::ReadingUser(e) | issue::Refused::Creating(e) => unavailable(&e, "issuing the key"),
            other => Refusal::new(StatusCode::FORBIDDEN, "sandbox_key_refused", format!("{other:?}")),
        })?;
        tracing::event!(
            target: "audit",
            tracing::Level::INFO,
            {
                event.name = "l8s.sandbox_key",
                l8s.action = "sandbox_key",
                l8s.decision = "allow",
                k8s.namespace.name = self.namespace,
                k8s.pod.name = bound.pod,
                user.name = user,
                l8s.label = label,
                l8s.class = class.as_str(),
                l8s.key_id = String::from(KeyHash::of(&issued.key)),
            }
        );
        Ok(issued)
    }

    fn refused(refused: &Refused, pod: Option<&str>) -> Refusal {
        let refusal = match refused {
            Refused::Token(why) => Refusal::new(StatusCode::FORBIDDEN, "sandbox_token_refused", why.clone()),
            Refused::NotClaimed => Refusal::new(
                StatusCode::CONFLICT,
                "not_claimed",
                "no SandboxClaim holds this pod's Sandbox yet; ask again later",
            ),
            Refused::Claim(why) => Refusal::new(StatusCode::FORBIDDEN, "sandbox_claim_refused", why.clone()),
        };
        audited(refusal, pod)
    }
}

/// `refusal`, with its audit line.
fn audited(refusal: Refusal, pod: Option<&str>) -> Refusal {
    tracing::event!(
        target: "audit",
        tracing::Level::INFO,
        {
            event.name = "l8s.sandbox_key",
            l8s.action = "sandbox_key",
            l8s.decision = "forbid",
            l8s.reason = refusal.code,
            k8s.pod.name = pod,
        }
    );
    refusal
}

fn unavailable(error: &kube::Error, doing: &str) -> Refusal {
    tracing::warn!(error.r#type = api_failure(error), "{doing} for a sandbox key failed");
    Refusal::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "sandbox_key_unavailable",
        format!("{doing} failed; ask again later"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_ends_before_the_sessions_policy_s_hour_by_any_clock_skew_kept_for() {
        assert!(LIFETIME + CLOCK_SKEW_MARGIN <= POLICY_LIFETIME);
    }

    #[test]
    fn only_a_token_shaped_as_a_service_account_s_is_reviewed() {
        let jwt = format!("{}.{}.{}", "a".repeat(36), "b".repeat(400), "c".repeat(342));
        assert!(token_shaped(&jwt));
        for not in ["", "l8s-0123", "a.b", "a..c", &"a.b.".repeat(3000)] {
            assert!(!token_shaped(not), "{not:.20}");
        }
    }

    #[test]
    fn reviews_are_bounded_for_every_caller_together() {
        let keys = Reviews::default();
        let now = Instant::now();
        let taken = (0..100).filter(|_| keys.may_review(now)).count();
        assert_eq!(taken, 20);
        assert!(keys.may_review(now + std::time::Duration::from_secs(1)));
    }
}
