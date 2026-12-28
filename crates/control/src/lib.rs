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
mod control;
pub mod crd;
mod lemonades;
mod watch;
mod wire;

pub use call::{
    Answer, Candidate, ErrorCode, ErrorReply, KeyHolder, ListedModel, ModelList, RequestOpened,
    ThinkingSwitch,
};
pub use control::{
    Control, DEFAULT_MAX_SESSION_LIFETIME, MemoryRefusal, STALE_AFTER, Stores, TAGS_HEADER,
    ToolCall,
};
pub use lemonades::defaults_of;
pub use watch::Agentgateway;
pub use wire::{KeyHash, Name, WireError};

mod sync {
    #[cfg(not(all(test, feature = "shuttle")))]
    pub use parking_lot::Mutex;
    #[cfg(all(test, feature = "shuttle"))]
    pub use shuttle_parking_lot::Mutex;
}
