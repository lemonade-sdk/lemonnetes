//! A request ends once, by a completion, refused or not, or a failure, and only that end is
//! audited. The only test in this binary that logs, as in `audit.rs`.

mod common;

use common::{
    Captured, DEPLOYMENT, NODE, World, denial, deployment, key_hash, name, put, remove, session,
    user,
};
use control::crd::Class;
use control::policy::Denial;
use control::{Answer, TraceId};
use kube::ResourceExt;

#[tokio::test]
async fn a_request_ends_once_and_only_its_end_is_audited() {
    let mut world = World::new();
    let (captured, _guard) = Captured::install();
    let refused = world
        .control
        .open_request(
            &key_hash("key-a"),
            TraceId::random(),
            None,
            None,
            Class::default(),
        )
        .unwrap()
        .request;
    world
        .control
        .dispatch(&key_hash("key-a"), refused, &name(DEPLOYMENT))
        .unwrap();
    put(
        &mut world.deployments,
        deployment(DEPLOYMENT, NODE, &["legal"]),
    );
    assert_eq!(
        denial(
            world
                .control
                .complete_request(&key_hash("key-a"), refused, Answer::Held)
        ),
        Denial::DeploymentServesOtherLabel
    );
    let after_end = captured.audit().len();

    for ended in [
        world
            .control
            .complete_request(&key_hash("key-a"), refused, Answer::Held),
        world
            .control
            .fail_request(&key_hash("key-a"), refused, None),
    ] {
        assert_eq!(denial(ended), Denial::UnknownRequest);
    }
    let unstarted = world
        .control
        .open_request(
            &key_hash("key-a"),
            TraceId::random(),
            None,
            None,
            Class::default(),
        )
        .unwrap()
        .request;
    assert_eq!(
        denial(
            world
                .control
                .complete_request(&key_hash("key-a"), unstarted, Answer::Held)
        ),
        Denial::RequestNotStarted
    );

    let actions: Vec<String> = captured.audit()[after_end..]
        .iter()
        .map(|line| line["l8s.action"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        actions,
        ["request_opened"],
        "nothing that didn't happen is audited"
    );

    // Its session gone, a request still ends, audited by the UIDs it was opened under.
    let bob = user("bob", &["finance"]);
    let bobs = world
        .control
        .open_request(
            &key_hash("key-b"),
            TraceId::random(),
            None,
            None,
            Class::default(),
        )
        .unwrap()
        .request;
    remove(&mut world.sessions, session("key-b", &bob, &["finance"]));
    world
        .control
        .fail_request(&key_hash("key-b"), bobs, None)
        .unwrap();
    let audit = captured.audit();
    let failed = audit.last().unwrap();
    for (field, value) in [
        ("l8s.action", "request_failed"),
        ("user.id", bob.uid().unwrap().as_str()),
        ("gen_ai.conversation.id", "session-key-b"),
    ] {
        assert_eq!(failed[field], value, "{field} in {failed}");
    }
    assert_eq!(failed["l8s.request"], bobs);
}
