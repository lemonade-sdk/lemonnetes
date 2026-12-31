//! Lemonnetes's tag rules: who may use a session, and which engines may serve it. A label is a set
//! of tags, and the empty label is public data.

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

/// Whether an agent's governor, GAS, may trust the gateway's /mcp for a key at `label`: whether no tool
/// that reaches the internet may serve it, by `tool_receives`'s rule, with tools served or not. Any Tool
/// may reach the internet, so with tools on, only a key with tags is beyond them.
pub fn mcp_trusted(label: &Label, tools: bool) -> bool {
    !tools || tool_receives(label, label, true).is_err()
}

/// How long the gateway and agentgateway wait for a tool's answer: each tool bounds its own work
/// within it.
pub const TOOL_ANSWER_TIMEOUT: Duration = Duration::from_secs(600);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_is_trusted_only_where_no_tool_reaching_the_internet_may_serve_the_key() {
        assert!(!mcp_trusted(&Label::public(), true), "a public key with tools on");
        assert!(mcp_trusted(&Label::new(["finance"]), true), "a tagged key");
        assert!(mcp_trusted(&Label::public(), false), "a public key with tools off");
        for label in [Label::public(), Label::new(["finance"])] {
            assert_eq!(mcp_trusted(&label, true), tool_receives(&label, &label, true).is_err());
        }
    }
}
