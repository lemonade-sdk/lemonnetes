use crate::crd::Class;
use crate::policy::{Denial, Label};
use k8s_openapi::jiff::Timestamp;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// The policy refused; `denial` says why.
    Denied,
    /// No session has this key hash, or its `User` is gone; or, with `denial`, the session
    /// expired.
    InvalidApiKey,
    /// The session may use what it named, but it isn't ready now. From `open_request`,
    /// `unready` lists the deployments serving the model; from `dispatch`, `denial` names the
    /// node or deployment.
    NotReady,
    /// The call doesn't fit the request's state, or names a request the key's session doesn't
    /// hold: a bug in the gateway, or a request it was told was cut.
    BadCall,
    /// Control can't decide now: its caches haven't listed everything yet, or a watch has
    /// failed for longer than `STALE_AFTER`.
    Unavailable,
}

/// A refused call. Only `code`, `denial`'s `reason`, and `unready` go to clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorReply {
    pub code: ErrorCode,
    pub denial: Option<Denial>,
    /// For `NotReady` from `open_request`: the deployments serving the model at the session's
    /// label.
    pub unready: Vec<String>,
}

impl From<ErrorCode> for ErrorReply {
    fn from(code: ErrorCode) -> Self {
        Self {
            code,
            denial: None,
            unready: Vec::new(),
        }
    }
}

impl From<Denial> for ErrorReply {
    fn from(denial: Denial) -> Self {
        let code = match denial {
            Denial::SessionExpired => ErrorCode::InvalidApiKey,
            Denial::NodeNotReady { .. } | Denial::DeploymentNotReady { .. } => ErrorCode::NotReady,
            Denial::UnknownRequest | Denial::RequestNotUnstarted | Denial::RequestNotStarted => ErrorCode::BadCall,
            _ => ErrorCode::Denied,
        };
        Self {
            code,
            denial: Some(denial),
            unready: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub deployment: String,
    pub model: String,
    /// When the `Model` it serves was created.
    pub model_created: Option<Timestamp>,
    pub node: String,
    /// The address and port of the ready endpoint, on `nodeName`, of the deployment's `engineServiceName`.
    pub endpoint: String,
    /// With a `Model` whose thinking is optional, its card's sampling for each mode.
    pub thinking: Option<ThinkingSwitch>,
}

/// A model's card's sampling for an answer without thinking and with it, as request fields.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThinkingSwitch {
    pub off: Map<String, Value>,
    pub on: Map<String, Value>,
}

/// Where a completing request's answer is: already sent, as a stream's goes out as it comes, or
/// held until the request completes, and withheld if it no longer passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Sent,
    Held,
}

/// Who holds a key: the `User`, by UID, and the session's label and class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyHolder {
    pub user: String,
    pub label: Label,
    /// The first class its requests are served as.
    pub class: Class,
}

/// How a request asks to be served: its class, and a field the gateway left out of it, which its
/// audit line names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Asked {
    pub class: Class,
    pub dropped: Option<&'static str>,
}

impl From<Class> for Asked {
    fn from(class: Class) -> Self {
        Self { class, dropped: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestOpened {
    pub request: u64,
    pub session: String,
    pub label: Label,
    pub candidates: Vec<Candidate>,
    /// Deployments at the session's label that would be candidates if they were ready: with no
    /// candidates, an empty list means none serves the label, and a full one that none is ready.
    pub unready: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelList {
    pub session: String,
    pub label: Label,
    /// Ascending by name, without duplicates.
    pub models: Vec<ListedModel>,
    /// The ready engines that serve them to the key, each once.
    pub engines: Vec<Candidate>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ListedModel {
    pub name: String,
    /// When its `Model` was created.
    pub created: Option<Timestamp>,
}
