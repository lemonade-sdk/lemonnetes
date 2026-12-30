use super::Label;

/// Why a call was refused. It carries labels and object names, never content, so a decision
/// stays explainable without exposing restricted data. Only `reason` goes to clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Denial {
    /// The session's `User` was deleted, or deleted and created again.
    UserRevoked,
    /// The session was deleted, or deleted and created again.
    SessionClosed,
    /// The session is past its `expiresAt`.
    SessionExpired,
    /// A session would live past the install's maximum lifetime from its creation: `latest` is
    /// the latest `expiresAt` allowed.
    ExpiryBeyondMaximum {
        latest: String,
    },
    LabelExceedsClearance {
        requested: Label,
        clearance: Label,
    },
    UnknownDeployment,
    /// The deployment serves another label than the session's. It names neither, since the
    /// deployment's can hold tags outside the session's clearance.
    DeploymentServesOtherLabel,
    /// No deployment of `model` serves the session's label.
    NoDeploymentForLabel {
        model: String,
    },
    /// The engines of `model` at the session's label don't serve the route the request came on,
    /// `route`; they serve `served`.
    RouteNotServed {
        model: String,
        route: String,
        served: Vec<String>,
    },
    /// The deployment doesn't serve `model`, which the request named.
    DeploymentServesOtherModel {
        model: String,
    },
    NodeNotReady {
        node: String,
    },
    /// The deployment came from a host's labels, and `node` no longer carries its host kind or
    /// a tag of its label.
    NodeNotTrusted {
        node: String,
    },
    DeploymentNotReady {
        deployment: String,
    },
    UnknownRequest,
    RequestNotUnstarted,
    RequestNotStarted,
    /// Its engine was retagged: a later version of it serves another label.
    RequestCut,
    /// A watch has failed for longer than control trusts its cache, so nothing can be checked.
    WatchFailing,
    /// No `Tool` of that name that control serves.
    UnknownTool,
    /// The tool isn't approved for one of the session's tags. It names none of them.
    ToolServesOtherLabel,
    /// The tool reaches the internet, so it serves public sessions only.
    InternetToolPublicOnly,
}

impl Denial {
    /// Whether it refuses only the engine dispatch named, so the request may go on to another:
    /// any other refusal of a dispatch ends the request.
    pub fn engine_unavailable(&self) -> bool {
        matches!(
            self,
            Denial::UnknownDeployment
                | Denial::DeploymentNotReady { .. }
                | Denial::NodeNotReady { .. }
        )
    }

    /// The denial's kind, for logs and error replies.
    pub fn reason(&self) -> &'static str {
        match self {
            Denial::UserRevoked => "user_revoked",
            Denial::SessionClosed => "session_closed",
            Denial::SessionExpired => "session_expired",
            Denial::ExpiryBeyondMaximum { .. } => "expiry_beyond_maximum",
            Denial::LabelExceedsClearance { .. } => "label_exceeds_clearance",
            Denial::UnknownDeployment => "unknown_deployment",
            Denial::DeploymentServesOtherLabel => "deployment_serves_other_label",
            Denial::NoDeploymentForLabel { .. } => "no_deployment_for_label",
            Denial::RouteNotServed { .. } => "route_not_served",
            Denial::DeploymentServesOtherModel { .. } => "deployment_serves_other_model",
            Denial::NodeNotReady { .. } => "node_not_ready",
            Denial::NodeNotTrusted { .. } => "node_not_trusted",
            Denial::DeploymentNotReady { .. } => "deployment_not_ready",
            Denial::UnknownRequest => "unknown_request",
            Denial::RequestNotUnstarted => "request_not_unstarted",
            Denial::RequestNotStarted => "request_not_started",
            Denial::RequestCut => "request_cut",
            Denial::WatchFailing => "watch_failing",
            Denial::UnknownTool => "unknown_tool",
            Denial::ToolServesOtherLabel => "tool_serves_other_label",
            Denial::InternetToolPublicOnly => "internet_tool_public_only",
        }
    }
}
