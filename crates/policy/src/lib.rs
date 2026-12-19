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
pub use label::Label;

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

/// How long the gateway and agentgateway wait for a tool's answer: each tool bounds its own work
/// within it.
pub const TOOL_ANSWER_TIMEOUT: Duration = Duration::from_secs(600);
