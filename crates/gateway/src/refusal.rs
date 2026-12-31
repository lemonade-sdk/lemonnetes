//! A refused request as a client sees it.

use control::policy::Denial;
use control::{ErrorCode, ErrorReply};
use http::StatusCode;

/// Seconds a client waits after a busy refusal: a full engine, the gateway's byte budget, or a
/// person's body share clears as soon as a request ends.
pub(crate) const RETRY_BUSY: u32 = 1;

/// Seconds a client waits after a not-ready refusal: an engine's start takes at least this long
/// (Qwen3-4B loaded in 2.8 to 3.4 s on a Strix Halo), so a sooner retry would likely be refused again.
pub(crate) const RETRY_NOT_READY: u32 = 5;

/// The status, a stable code, and a message without content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    /// The request's field the refusal names, as `OpenAI`'s errors carry it.
    pub param: Option<String>,
    /// What to do about it, apart from the reason, so the message stays short.
    pub hint: Option<&'static str>,
    /// Whether the audit trail holds this refusal's line already, as control writes one for each
    /// decision it refuses, or needs none, as for an engine that failed a request that ends as
    /// failed.
    pub audited: bool,
}

impl Refusal {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            param: None,
            hint: None,
            audited: false,
        }
    }

    #[must_use]
    pub fn hint(self, hint: &'static str) -> Self {
        Self {
            hint: Some(hint),
            ..self
        }
    }

    #[must_use]
    pub fn param(self, field: impl Into<String>) -> Self {
        Self {
            param: Some(field.into()),
            ..self
        }
    }

    #[must_use]
    pub fn audited(self) -> Self {
        Self { audited: true, ..self }
    }

    pub fn retry_after(&self) -> Option<u32> {
        match (self.status, self.code) {
            (
                StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE,
                "engine_busy" | "gateway_busy" | "user_bodies_busy",
            ) => Some(RETRY_BUSY),
            (StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE, _) => Some(RETRY_NOT_READY),
            _ => None,
        }
    }

    /// The one refusal an unauthenticated caller gets, whatever was wrong with the key.
    pub fn invalid_key() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "invalid_api_key",
            "the request has no open, unexpired key",
        )
        .hint("send one as Authorization: Bearer <key> or x-api-key: <key>")
    }

    pub fn not_ready() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "not_ready",
            "the model's engine for this key isn't ready",
        )
        .hint("try again shortly")
    }

    fn decided(reply: &ErrorReply) -> Self {
        let reason = reply.denial.as_ref().map(Denial::reason);
        let unauthenticated = reply.code == ErrorCode::InvalidApiKey
            || matches!(
                reply.denial,
                Some(Denial::ExpiryBeyondMaximum { .. } | Denial::SessionClosed | Denial::UserRevoked)
            );
        if unauthenticated {
            return Self::invalid_key();
        }
        if matches!(reply.denial, Some(Denial::WatchFailing)) {
            return Self::decided(&ErrorReply::from(ErrorCode::Unavailable));
        }
        if let Some(Denial::RouteNotServed { route, served, .. }) = &reply.denial {
            return Self::new(
                StatusCode::BAD_REQUEST,
                "route_not_served",
                format!(
                    "that model's engines at this key's tags don't serve {route}; they serve {}. Send the request there, or use a model that serves {route}",
                    served.join(", ")
                ),
            );
        }
        match reply.code {
            ErrorCode::Denied => {
                let (message, hint) = match &reply.denial {
                    Some(Denial::NoDeploymentForLabel { model }) => (
                        format!("no engine serves {model} at this key's tags"),
                        "use a model that /v1/models lists, or ask an operator to declare an engine for these tags, as https://github.com/lemonade-sdk/lemonnetes/blob/main/docs/playbooks/lemonade-on-kubernetes.md#give-each-person-a-key shows",
                    ),
                    Some(Denial::LabelExceedsClearance { .. }) => (
                        "this key's tags are beyond its person's clearance".to_owned(),
                        "ask an operator for a key within that clearance",
                    ),
                    Some(
                        Denial::UnknownDeployment
                        | Denial::DeploymentServesOtherLabel
                        | Denial::DeploymentServesOtherModel { .. }
                        | Denial::RequestCut
                        | Denial::NodeNotTrusted { .. },
                    ) => (
                        "the model's engine was removed, replaced, or retagged, or its host stopped being trusted for these tags, during this request".to_owned(),
                        "send it again",
                    ),
                    Some(Denial::UnknownTool) => (
                        "no tool of that name serves this key".to_owned(),
                        "call one that tools/list lists",
                    ),
                    Some(Denial::ToolServesOtherLabel) => (
                        "that tool isn't approved for every tag of this key".to_owned(),
                        "call one that tools/list lists, or ask an operator to approve it for these tags, as https://github.com/lemonade-sdk/lemonnetes/blob/main/docs/playbooks/shared-tools.md#turn-tools-on shows",
                    ),
                    Some(Denial::InternetToolPublicOnly) => (
                        "that tool reaches the internet, so it serves only keys without tags".to_owned(),
                        "call it with a key that has none",
                    ),
                    _ => (
                        "this key may not use that model".to_owned(),
                        "use a model that /v1/models lists",
                    ),
                };
                Self::new(StatusCode::FORBIDDEN, reason.unwrap_or("denied"), message).hint(hint)
            }
            ErrorCode::NotReady => Self {
                code: reason.unwrap_or("not_ready"),
                ..Self::not_ready()
            },
            ErrorCode::Unavailable => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "the gateway can't decide right now",
            )
            .hint("try again shortly"),
            ErrorCode::InvalidApiKey | ErrorCode::BadCall => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                reason.unwrap_or("internal_error"),
                "the gateway lost track of this request",
            )
            .hint("send it again, and if it recurs, report it with l8s logs gateway"),
        }
    }
}

impl From<ErrorReply> for Refusal {
    fn from(reply: ErrorReply) -> Self {
        Self::decided(&reply).audited()
    }
}

#[cfg(test)]
mod tests;
