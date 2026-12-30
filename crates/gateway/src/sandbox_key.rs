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

/// How long a sandbox's key works; its pod asks again before then.
const LIFETIME: SignedDuration = SignedDuration::from_hours(1);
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
