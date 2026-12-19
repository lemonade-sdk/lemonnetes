//! A refused request as a client sees it.

use control::{ErrorCode, ErrorReply};
use http::StatusCode;
use policy::Denial;

/// Seconds a client waits after a busy refusal: a full engine, the gateway's byte budget, or a
/// person's body share clears as soon as a request ends.
pub const RETRY_BUSY: u32 = 1;

/// Seconds a client waits after a not-ready refusal: an engine's start takes at least this long
/// (Qwen3-4B loaded in 2.8 to 3.4 s on a Strix Halo), so a sooner retry would likely be refused again.
pub const RETRY_NOT_READY: u32 = 5;

/// The status, a stable code, and a message without content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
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
            audited: false,
        }
    }

    #[must_use]
    pub fn audited(self) -> Self {
        Self {
            audited: true,
            ..self
        }
    }

    /// Seconds a client should wait before retrying, for the 429s and 503s that clients retry.
    pub fn retry_after(&self) -> Option<u32> {
        match (self.status, self.code) {
            (
                StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE,
                "engine_busy" | "gateway_busy" | "user_bodies_busy",
            ) => Some(RETRY_BUSY),
            (StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE, _) => {
                Some(RETRY_NOT_READY)
            }
            _ => None,
        }
    }

    /// The one refusal an unauthenticated caller gets, whatever was wrong with the key.
    pub fn invalid_key() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "invalid_api_key",
            "send a key that is open and unexpired, as Authorization: Bearer <key> or x-api-key: <key>",
        )
    }

    /// The refusal for control's `reply`.
    fn decided(reply: &ErrorReply) -> Self {
        let reason = reply.denial.as_ref().map(Denial::reason);
        let unauthenticated = reply.code == ErrorCode::InvalidApiKey
            || matches!(
                reply.denial,
                Some(
                    Denial::ExpiryBeyondMaximum { .. }
                        | Denial::SessionClosed
                        | Denial::UserRevoked
                )
            );
        if unauthenticated {
            tracing::info!(reason = reason.unwrap_or("unknown_key"), "refused a key");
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
            ErrorCode::Denied => Self::new(
                StatusCode::FORBIDDEN,
                reason.unwrap_or("denied"),
                match reply.denial {
                    Some(Denial::NoDeploymentForLabel { .. }) => {
                        "no engine serves that model at this key's tags: use a model that /v1/models lists, or ask an operator to declare an engine for these tags, as https://github.com/lemonade-sdk/lemonnetes/blob/main/docs/playbooks/lemonade-on-kubernetes.md#give-each-person-a-key shows"
                    }
                    Some(Denial::LabelExceedsClearance { .. }) => {
                        "this key's tags are beyond its person's clearance: ask an operator for a key within that clearance"
                    }
                    Some(
                        Denial::UnknownDeployment
                        | Denial::DeploymentServesOtherLabel
                        | Denial::DeploymentServesOtherModel { .. }
                        | Denial::RequestCut
                        | Denial::NodeNotTrusted { .. },
                    ) => {
                        "the model's engine was removed, replaced, or retagged, or its host stopped being trusted for these tags, during this request: send it again"
                    }
                    Some(Denial::UnknownTool) => {
                        "no tool of that name serves this key: call one that tools/list lists"
                    }
                    Some(Denial::ToolServesOtherLabel) => {
                        "that tool isn't approved for every tag of this key: call one that tools/list lists, or ask an operator to approve it for these tags, as https://github.com/lemonade-sdk/lemonnetes/blob/main/docs/playbooks/shared-tools.md#turn-tools-on shows"
                    }
                    Some(Denial::InternetToolPublicOnly) => {
                        "that tool reaches the internet, so it serves only keys without tags: call it with a key that has none"
                    }
                    _ => "this key may not use that model: use a model that /v1/models lists",
                },
            ),
            ErrorCode::NotReady => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                reason.unwrap_or("not_ready"),
                "the model's engine for this key isn't ready; try again shortly",
            ),
            ErrorCode::Unavailable => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "the gateway can't decide right now; try again shortly",
            ),
            ErrorCode::InvalidApiKey | ErrorCode::BadCall => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                reason.unwrap_or("internal_error"),
                "the gateway lost track of this request: send it again, and if it recurs, report it with l8s logs gateway",
            ),
        }
    }
}

impl From<ErrorReply> for Refusal {
    fn from(reply: ErrorReply) -> Self {
        Self::decided(&reply).audited()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_map_to_the_statuses_clients_act_on() {
        let cases = [
            (
                ErrorReply::from(Denial::NoDeploymentForLabel {
                    model: "m".to_owned(),
                }),
                StatusCode::FORBIDDEN,
            ),
            (
                ErrorReply::from(Denial::DeploymentNotReady {
                    deployment: "d".to_owned(),
                }),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                ErrorReply::from(ErrorCode::Unavailable),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
        ];
        for (reply, status) in cases {
            assert_eq!(Refusal::from(reply.clone()).status, status, "{reply:?}");
        }
    }

    #[test]
    fn a_refused_key_learns_where_its_fix_is_documented() {
        for denial in [
            Denial::NoDeploymentForLabel {
                model: "m".to_owned(),
            },
            Denial::ToolServesOtherLabel,
        ] {
            let refusal = Refusal::from(ErrorReply::from(denial));
            let (page, anchor) = refusal
                .message
                .split_once("/blob/main/")
                .and_then(|(_, rest)| rest.split_once(' '))
                .and_then(|(link, _)| link.split_once('#'))
                .expect(&refusal.message);
            let doc = std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .join(page),
            )
            .unwrap();
            assert!(
                doc.lines()
                    .filter_map(|l| l.strip_prefix("## "))
                    .any(|h| h.to_lowercase().replace(' ', "-") == anchor),
                "{page} has no heading for #{anchor}"
            );
        }
    }

    #[test]
    fn only_the_429s_and_503s_say_when_to_retry() {
        let after = |status, code| Refusal::new(status, code, "m").retry_after();
        assert_eq!(after(StatusCode::TOO_MANY_REQUESTS, "engine_busy"), Some(1));
        assert_eq!(
            after(StatusCode::TOO_MANY_REQUESTS, "user_bodies_busy"),
            Some(1)
        );
        assert_eq!(
            after(StatusCode::SERVICE_UNAVAILABLE, "gateway_busy"),
            Some(1)
        );
        for code in [
            "deployment_not_ready",
            "node_not_ready",
            "not_ready",
            "unavailable",
        ] {
            assert_eq!(
                after(StatusCode::SERVICE_UNAVAILABLE, code),
                Some(5),
                "{code}"
            );
        }
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::BAD_GATEWAY,
        ] {
            assert_eq!(after(status, "x"), None, "{status}");
        }
        assert_eq!(Refusal::invalid_key().retry_after(), None);
    }

    #[test]
    fn an_unauthenticated_caller_learns_nothing_about_the_key() {
        for reply in [
            ErrorReply::from(ErrorCode::InvalidApiKey),
            ErrorReply::from(Denial::SessionExpired),
            ErrorReply::from(Denial::ExpiryBeyondMaximum {
                latest: "2026-12-30T00:00:00Z".to_owned(),
            }),
            ErrorReply::from(Denial::SessionClosed),
            ErrorReply::from(Denial::UserRevoked),
        ] {
            assert_eq!(Refusal::from(reply), Refusal::invalid_key().audited());
        }
    }
}
