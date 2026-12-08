//! Lemonnetes's tag rules: who may use a session, and which engines may serve it. A label is a set
//! of tags, and the empty label is public data.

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

mod denial;
mod label;

use std::time::Duration;

pub use denial::Denial;
pub use label::{Label, Tag};

/// Someone cleared for `clearance` may use a session at `label` only if it's within that.
pub fn within_clearance(label: &Label, clearance: &Label) -> Result<(), Denial> {
    if label.is_subset(clearance) {
        Ok(())
    } else {
        Err(Denial::LabelExceedsClearance {
            requested: label.clone(),
            clearance: clearance.clone(),
        })
    }
}

/// An engine labeled `engine` serves a session at `label` only if it's exactly that: each engine
/// serves one label, so data of different labels never shares one.
pub fn serves(label: &Label, engine: &Label) -> Result<(), Denial> {
    if label == engine {
        Ok(())
    } else {
        Err(Denial::DeploymentServesOtherLabel)
    }
}

/// A tool approved for `approved` may receive a session's data at `label` if every tag of it is
/// approved, and only public data if it reaches the internet, whatever it's approved for. A tool
/// keeps nothing between calls, so it needn't serve one label alone, as an engine does.
pub fn tool_receives(label: &Label, approved: &Label, internet: bool) -> Result<(), Denial> {
    if internet && *label != Label::public() {
        Err(Denial::InternetToolPublicOnly)
    } else if label.is_subset(approved) {
        Ok(())
    } else {
        Err(Denial::ToolServesOtherLabel)
    }
}

/// Who makes a call, by kind, never by identity: tool servers label what they start with it, and
/// approval rules may depend on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerKind {
    Person,
    /// An agent with a person present to approve its calls, such as Claude Code in a workspace.
    AgentSupervised,
    /// An agent with no one watching.
    AgentUnattended,
    Unknown,
}

impl CallerKind {
    /// The header the gateway sets it in, and the label tool servers put it on.
    pub const HEADER: &str = "l8s-caller-kind";
    pub const LABEL: &str = "l8s.lemonade-server.ai/caller-kind";

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::AgentSupervised => "agent-supervised",
            Self::AgentUnattended => "agent-unattended",
            Self::Unknown => "unknown",
        }
    }

    /// The kind `value` names, or `Unknown`.
    pub fn parse(value: &str) -> Self {
        [Self::Person, Self::AgentSupervised, Self::AgentUnattended]
            .into_iter()
            .find(|kind| kind.as_str() == value)
            .unwrap_or(Self::Unknown)
    }
}

/// How long the gateway and agentgateway wait for a tool's answer: each tool bounds its own work
/// within it.
pub const TOOL_ANSWER_TIMEOUT: Duration = Duration::from_secs(600);
