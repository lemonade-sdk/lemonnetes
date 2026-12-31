//! The audit trail: one JSON line per decision, written before the reply, naming people and
//! sessions by UID alone. It's the only test in this binary that logs, since tracing caches which
//! callsites a subscriber wants across the threads tests run on.

mod common;

use common::{
    Captured, DEPLOYMENT, MODEL, NODE, OTHER_DEPLOYMENT, World, denial, key_hash, name, put, remove, session, user,
};
use control::crd::Class;
use control::policy::Denial;
use control::{Answer, Asked, TraceId};
use kube::ResourceExt;

#[tokio::test]
async fn each_decision_is_audited_before_its_reply_by_uid_alone() {
    let mut world = World::new();
    let (captured, _guard) = Captured::install();

    let open = |key: &str, model: Option<&str>, class| {
        let model = model.map(name);
        world
            .control
            .open_request(&key_hash(key), TraceId::random(), model.as_ref(), class)
    };
    let opened = open("key-a", Some(MODEL), Class::Agent).unwrap();
    let after_open = captured.audit();
    assert_eq!(after_open[0]["l8s.class"], "agent", "the class it's served as");
    world
        .control
        .dispatch(&key_hash("key-a"), opened.request, &name(DEPLOYMENT))
        .unwrap();
    let after_dispatch = captured.audit();
    world
        .control
        .complete_request(&key_hash("key-a"), opened.request, Answer::Held)
        .unwrap();
    let after_complete = captured.audit();
    let refused = open("key-b", Some("unknown-model"), Class::default());
    let after_refusal = captured.audit();
    let bobs = open("key-b", None, Class::default()).unwrap().request;
    world
        .control
        .dispatch(&key_hash("key-b"), bobs, &name(DEPLOYMENT))
        .unwrap();
    let bob = user("bob", &["finance"]);
    remove(&mut world.sessions, session("key-b", &bob, &["finance"]));
    assert_eq!(
        denial(world.control.complete_request(&key_hash("key-b"), bobs, Answer::Held)),
        Denial::SessionClosed
    );
    let after_end = captured.audit();

    let counts = [
        &after_open,
        &after_dispatch,
        &after_complete,
        &after_refusal,
        &after_end,
    ]
    .map(Vec::len);
    assert_eq!(counts, [1, 2, 3, 4, 7], "each line is written before its reply");
    let granted = &after_complete[1];
    let alice = user("alice", &[]).uid().unwrap();
    for (field, value) in [
        ("event.name", "l8s.decision"),
        ("l8s.action", "granted"),
        ("l8s.decision", "allow"),
        ("user.id", alice.as_str()),
        ("gen_ai.conversation.id", "session-key-a"),
        ("l8s.label", "finance"),
        ("gen_ai.request.model", MODEL),
        ("l8s.deployment", DEPLOYMENT),
        ("k8s.node.name", NODE),
    ] {
        assert_eq!(granted[field], value, "{field} in {granted}");
    }
    assert_eq!(granted["l8s.request"], opened.request);
    assert_eq!(after_complete[2]["l8s.action"], "request_completed");
    assert_eq!(after_complete[2]["l8s.answer"], "delivered");
    assert!(matches!(denial(refused), Denial::NoDeploymentForLabel { .. }));
    assert_eq!(after_refusal[3]["l8s.decision"], "forbid");
    assert_eq!(after_refusal[3]["l8s.reason"], "no_deployment_for_label");
    let ended = &after_end[6];
    for (field, value) in [
        ("l8s.action", "request_completed"),
        ("l8s.decision", "forbid"),
        ("l8s.reason", "session_closed"),
        ("user.id", bob.uid().unwrap().as_str()),
        ("gen_ai.conversation.id", "session-key-b"),
        ("l8s.answer", "withheld"),
    ] {
        assert_eq!(ended[field], value, "{field} in {ended}");
    }
    assert_eq!(ended["l8s.request"], bobs);

    a_sent_answer_ending_after_its_session_closed_is_audited_as_delivered(&mut world, &captured);
    a_label_is_audited_as_its_tags_sorted_and_joined_by_commas(&mut world, &captured);
    a_field_the_gateway_left_out_is_named_on_the_requests_opened_line(&world, &captured);
    a_moved_request_is_audited_on_each_engine(&mut world, &captured);

    for who in ["alice", "bob"] {
        assert!(!captured.text().contains(who), "{}", captured.text());
    }
}

/// An answer sent as it came, as a stream's is, whose session closed before its end: refused, but
/// delivered.
fn a_sent_answer_ending_after_its_session_closed_is_audited_as_delivered(world: &mut World, captured: &Captured) {
    let streamed = world
        .control
        .open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name(MODEL)),
            Class::default(),
        )
        .unwrap()
        .request;
    world
        .control
        .dispatch(&key_hash("key-a"), streamed, &name(DEPLOYMENT))
        .unwrap();
    remove(
        &mut world.sessions,
        session("key-a", &user("alice", &["finance", "legal"]), &["finance"]),
    );
    assert_eq!(
        denial(
            world
                .control
                .complete_request(&key_hash("key-a"), streamed, Answer::Sent)
        ),
        Denial::SessionClosed
    );
    let sent = captured.audit().pop().unwrap();
    for (field, value) in [
        ("l8s.action", "request_completed"),
        ("l8s.decision", "forbid"),
        ("l8s.reason", "session_closed"),
        ("l8s.answer", "delivered"),
    ] {
        assert_eq!(sent[field], value, "{field} in {sent}");
    }
}

fn a_label_is_audited_as_its_tags_sorted_and_joined_by_commas(world: &mut World, captured: &Captured) {
    let alice = user("alice", &["finance", "legal"]);
    put(&mut world.sessions, session("key-c", &alice, &["legal", "finance"]));
    let _refused = world.control.open_request(
        &key_hash("key-c"),
        TraceId::random(),
        Some(&name(MODEL)),
        Class::default(),
    );
    let line = captured.audit().pop().unwrap();
    assert_eq!(line["l8s.label"], "finance,legal", "{line}");
}

fn a_field_the_gateway_left_out_is_named_on_the_requests_opened_line(world: &World, captured: &Captured) {
    let asked = Asked {
        class: Class::Interactive,
        dropped: Some("id_slot"),
    };
    let opened = world
        .control
        .open_request(&key_hash("key-c"), TraceId::random(), None, asked);
    assert!(opened.is_ok());
    let line = captured.audit().pop().unwrap();
    assert_eq!(line["l8s.action"], "request_opened", "{line}");
    assert_eq!(line["l8s.dropped"], "id_slot", "{line}");
}

fn a_moved_request_is_audited_on_each_engine(world: &mut World, captured: &Captured) {
    let alice = user("alice", &["finance", "legal"]);
    put(&mut world.sessions, session("key-d", &alice, &["finance"]));
    let key = key_hash("key-d");
    let opened = world
        .control
        .open_request(&key, TraceId::random(), Some(&name(MODEL)), Class::default())
        .unwrap();
    world.control.dispatch(&key, opened.request, &name(DEPLOYMENT)).unwrap();
    world.control.requeue_request(&key, opened.request).unwrap();
    world
        .control
        .dispatch(&key, opened.request, &name(OTHER_DEPLOYMENT))
        .unwrap();
    let lines = captured.audit();
    let moved = &lines[lines.len() - 3..];
    for (line, (action, deployment)) in moved.iter().zip([
        ("granted", DEPLOYMENT),
        ("request_requeued", DEPLOYMENT),
        ("granted", OTHER_DEPLOYMENT),
    ]) {
        assert_eq!(line["l8s.action"], action, "{line}");
        assert_eq!(line["l8s.decision"], "allow", "{line}");
        assert_eq!(line["l8s.deployment"], deployment, "{line}");
        assert_eq!(line["l8s.request"], opened.request, "{line}");
        assert_eq!(line["trace_id"], moved[0]["trace_id"], "{line}");
    }
}
