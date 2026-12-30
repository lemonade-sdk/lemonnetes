//! Lemonnetes `control`, the policy decision point: decides on metadata only, from kube's caches of
//! the operator's custom resources, the sessions, Nodes, and engine `EndpointSlices`.

#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::dbg_macro,
        clippy::indexing_slicing
    )
)]

mod call;
pub mod crd;
mod decide;
mod facts;
pub mod issue;
pub mod policy;
pub mod sandbox;
mod wire;
mod writers;

pub use call::{
    Answer, Candidate, ErrorCode, ErrorReply, KeyHolder, ListedModel, ModelList, RequestOpened, ThinkingSwitch,
};
pub use decide::{TAGS_HEADER, ToolCall};
pub use facts::{Control, DEFAULT_MAX_SESSION_LIFETIME, STALE_AFTER, Stores, api_failure};
pub use wire::{KeyHash, Name, TraceId, WireError};
pub use writers::Agentgateway;
pub use writers::lemonades::defaults_of;
