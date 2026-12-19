//! The tag rules: a session within its person's clearance, on an engine of exactly its label,
//! and with tools approved for each of its tags.

use control::policy::{self, Denial, Label};

#[test]
fn a_session_is_usable_only_within_its_persons_clearance() {
    let clearance = Label::new(["finance", "legal"]);

    for usable in [Label::public(), Label::new(["finance"]), clearance.clone()] {
        assert_eq!(policy::within_clearance(&usable, &clearance), Ok(()));
    }
    assert_eq!(
        policy::within_clearance(&Label::new(["finance", "hr"]), &clearance),
        Err(Denial::LabelExceedsClearance {
            requested: Label::new(["finance", "hr"]),
            clearance,
        })
    );
}

#[test]
fn an_engine_serves_only_sessions_of_exactly_its_label() {
    let engine = Label::new(["finance", "legal"]).meet(&Label::new(["finance", "hr", "legal"]));

    assert_eq!(engine, Label::new(["finance", "legal"]));
    assert_eq!(
        policy::serves(&Label::new(["legal", "finance"]), &engine),
        Ok(())
    );
    for other in [
        Label::new(["finance"]),
        Label::new(["finance", "hr", "legal"]),
        Label::public(),
    ] {
        assert_eq!(
            policy::serves(&other, &engine),
            Err(Denial::DeploymentServesOtherLabel)
        );
    }
    assert_eq!(policy::serves(&Label::public(), &Label::public()), Ok(()));
    assert_eq!(
        Label::new(["legal", "finance"]).to_string(),
        "finance,legal"
    );
}

#[test]
fn a_tool_receives_sessions_whose_every_tag_it_is_approved_for() {
    let approved = Label::new(["finance", "legal"]);

    for label in [
        Label::public(),
        Label::new(["finance"]),
        Label::new(["legal", "finance"]),
    ] {
        assert_eq!(policy::tool_receives(&label, &approved, false), Ok(()));
    }
    for label in [Label::new(["hr"]), Label::new(["finance", "hr"])] {
        assert_eq!(
            policy::tool_receives(&label, &approved, false),
            Err(Denial::ToolServesOtherLabel)
        );
    }
}

#[test]
fn a_tool_that_reaches_the_internet_receives_public_sessions_only_whatever_it_is_approved_for() {
    let approved = Label::new(["finance"]);

    assert_eq!(
        policy::tool_receives(&Label::public(), &approved, true),
        Ok(())
    );
    assert_eq!(
        policy::tool_receives(&Label::new(["finance"]), &approved, true),
        Err(Denial::InternetToolPublicOnly)
    );
}
