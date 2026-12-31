//! Control's decisions over its caches: a request's arrival, dispatch, and end; who may use which
//! engine; which started requests a change refuses at their end; and when control can't decide at
//! all.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::{
    DEPLOYMENT, ENDPOINT, ENDPOINT_ADDRESS, MODEL, NAMESPACE, NODE, OTHER_DEPLOYMENT, OTHER_NODE, World, code, denial,
    deployment, endpoint_slice, key_hash, model, name, node, put, remove, session, user, user_with_uid,
};
use control::crd::{Class, EngineKind, HOST_KIND_LABEL, ModelDeployment, User};
use control::policy::Denial;
use control::{Answer, Control, DEFAULT_MAX_SESSION_LIFETIME, ErrorCode, ErrorReply, STALE_AFTER, TraceId};
use k8s_openapi::api::discovery::v1::EndpointPort;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use k8s_openapi::jiff::{SignedDuration, Timestamp};
use kube::runtime::watcher;
use kube::{Config, Resource, ResourceExt};

/// Opens a request for `key` and starts it on `deployment`.
fn started(world: &World, key: &str, deployment: &str) -> u64 {
    let request = world
        .control
        .open_request(
            &key_hash(key),
            TraceId::random(),
            Some(&name(MODEL)),
            None,
            Class::default(),
        )
        .unwrap()
        .request;
    world
        .control
        .dispatch(&key_hash(key), request, &name(deployment))
        .unwrap();
    request
}

#[tokio::test]
async fn a_key_acts_only_on_its_own_sessions_requests() {
    let world = World::new();
    let alices = world
        .control
        .open_request(&key_hash("key-a"), TraceId::random(), None, None, Class::default())
        .unwrap()
        .request;

    for refused in [
        world
            .control
            .dispatch(&key_hash("key-b"), alices, &name(DEPLOYMENT))
            .map(drop),
        world.control.complete_request(&key_hash("key-b"), alices, Answer::Held),
        world.control.fail_request(&key_hash("key-b"), alices, None),
    ] {
        assert_eq!(refused.clone().unwrap_err().code, ErrorCode::BadCall);
        assert_eq!(denial(refused), Denial::UnknownRequest);
    }
    assert_eq!(
        code(
            world
                .control
                .open_request(&key_hash("key-nobody"), TraceId::random(), None, None, Class::default())
        ),
        ErrorCode::InvalidApiKey
    );
}

#[tokio::test]
async fn a_request_starts_once_and_completes_only_once_started() {
    let world = World::new();
    let request = world
        .control
        .open_request(&key_hash("key-a"), TraceId::random(), None, None, Class::default())
        .unwrap()
        .request;

    assert_eq!(
        denial(
            world
                .control
                .complete_request(&key_hash("key-a"), request, Answer::Held)
        ),
        Denial::RequestNotStarted
    );
    world
        .control
        .dispatch(&key_hash("key-a"), request, &name(DEPLOYMENT))
        .unwrap();
    assert_eq!(
        denial(world.control.dispatch(&key_hash("key-a"), request, &name(DEPLOYMENT))),
        Denial::RequestNotUnstarted
    );
    world
        .control
        .complete_request(&key_hash("key-a"), request, Answer::Held)
        .unwrap();
    assert_eq!(
        denial(
            world
                .control
                .complete_request(&key_hash("key-a"), request, Answer::Held)
        ),
        Denial::UnknownRequest,
        "a request ends once"
    );
}

#[tokio::test]
async fn a_request_belongs_to_the_session_object_it_was_opened_under() {
    let mut world = World::new();
    let request = world
        .control
        .open_request(&key_hash("key-b"), TraceId::random(), None, None, Class::default())
        .unwrap()
        .request;

    let mut again = session("key-b", &user("bob", &["finance"]), &[]);
    again.meta_mut().uid = Some("session-key-b-again".to_owned());
    put(&mut world.sessions, again);

    assert_eq!(
        denial(world.control.dispatch(&key_hash("key-b"), request, &name(DEPLOYMENT))),
        Denial::UnknownRequest,
        "a session created again under the key, here public, doesn't inherit its requests"
    );
}

#[tokio::test]
async fn a_request_for_a_model_starts_only_where_that_model_is_served() {
    let mut world = World::new();
    put(&mut world.models, model("other", "Other-GGUF", &["finance"]));
    let mut serving_other = deployment("engine-other-model", NODE, &["finance"]);
    serving_other.spec.model_name = "other".to_owned();
    put(&mut world.deployments, serving_other);
    put(
        &mut world.endpoint_slices,
        endpoint_slice("engine-other-model", NODE, true),
    );
    world.register(&[DEPLOYMENT, OTHER_DEPLOYMENT, "engine-other-model"]);

    let named = world
        .control
        .open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name(MODEL)),
            None,
            Class::default(),
        )
        .unwrap()
        .request;
    assert_eq!(
        denial(
            world
                .control
                .dispatch(&key_hash("key-a"), named, &name("engine-other-model"))
        ),
        Denial::DeploymentServesOtherModel {
            model: MODEL.to_owned()
        }
    );
    let routed = world
        .control
        .open_request(&key_hash("key-a"), TraceId::random(), None, None, Class::default())
        .unwrap()
        .request;
    world
        .control
        .dispatch(&key_hash("key-a"), routed, &name("engine-other-model"))
        .unwrap();
}

/// What a key's next request on `deployment` comes to: "ok", its denial's reason, or its code.
fn next_on(world: &World, key: &str, deployment: &str) -> String {
    let dispatched = world
        .control
        .open_request(
            &key_hash(key),
            TraceId::random(),
            Some(&name(MODEL)),
            None,
            Class::default(),
        )
        .and_then(|opened| {
            world
                .control
                .dispatch(&key_hash(key), opened.request, &name(deployment))
        });
    outcome(dispatched)
}

fn outcome<T>(result: Result<T, ErrorReply>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(ErrorReply {
            denial: Some(denial), ..
        }) => denial.reason().to_owned(),
        Err(reply) => format!("{:?}", reply.code),
    }
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one change a row")]
async fn each_change_is_checked_at_a_started_requests_end_and_at_the_keys_next_request() {
    type Change = Box<dyn Fn(&mut World)>;
    // What's done before the requests start, the change after, and bob's end, bob's next, and alice's end.
    type Row = (
        &'static str,
        Option<Change>,
        Change,
        &'static str,
        &'static str,
        &'static str,
    );
    let bob = || user("bob", &["finance"]);
    let bobs = |change: Box<dyn Fn(&mut control::crd::Session)>| -> Change {
        Box::new(move |world: &mut World| {
            let mut changed = session("key-b", &bob(), &["finance"]);
            change(&mut changed);
            put(&mut world.sessions, changed);
        })
    };
    let maximum = SignedDuration::try_from(DEFAULT_MAX_SESSION_LIFETIME).unwrap();
    // Bob's request runs on engine-test on node-a, and alice's on engine-other on node-b.
    let rows: Vec<Row> = vec![
        (
            "bob's User deleted",
            None,
            Box::new(move |w| remove(&mut w.users, bob())),
            "user_revoked",
            "InvalidApiKey",
            "ok",
        ),
        (
            "bob's User being deleted",
            None,
            Box::new(move |w| {
                let mut going = bob();
                going.meta_mut().deletion_timestamp = Some(Time(Timestamp::now()));
                put(&mut w.users, going);
            }),
            "user_revoked",
            "InvalidApiKey",
            "ok",
        ),
        (
            "bob's User made again",
            None,
            Box::new(|w| {
                put(&mut w.users, user_with_uid("bob", "uid-bob-again", &["finance"]));
            }),
            "user_revoked",
            "InvalidApiKey",
            "ok",
        ),
        (
            "bob's clearance narrowed",
            None,
            Box::new(|w| put(&mut w.users, user("bob", &[]))),
            "label_exceeds_clearance",
            "label_exceeds_clearance",
            "ok",
        ),
        (
            "bob's Session being deleted",
            None,
            bobs(Box::new(|s| {
                s.meta_mut().deletion_timestamp = Some(Time(Timestamp::now()));
            })),
            "session_closed",
            "InvalidApiKey",
            "ok",
        ),
        (
            "bob's Session made again",
            None,
            bobs(Box::new(|s| {
                s.meta_mut().uid = Some("session-key-b-again".to_owned());
            })),
            "session_closed",
            "ok",
            "ok",
        ),
        (
            "bob's Session expired",
            None,
            bobs(Box::new(|s| {
                s.spec.expiration_time = Time(Timestamp::now() - SignedDuration::from_secs(1));
            })),
            "session_expired",
            "session_expired",
            "ok",
        ),
        (
            "bob's Session past the maximum lifetime",
            None,
            bobs(Box::new(move |s| {
                let created = s.creation_timestamp().unwrap().0;
                s.spec.expiration_time = Time(created + maximum + SignedDuration::from_hours(1));
            })),
            "expiry_beyond_maximum",
            "expiry_beyond_maximum",
            "ok",
        ),
        (
            "bob's engine retagged",
            None,
            Box::new(|w| {
                put(&mut w.deployments, deployment(DEPLOYMENT, NODE, &["finance", "legal"]));
            }),
            "deployment_serves_other_label",
            "deployment_serves_other_label",
            "ok",
        ),
        (
            "bob's engine made again at its label",
            None,
            Box::new(|w| {
                let mut again = deployment(DEPLOYMENT, NODE, &["finance"]);
                again.meta_mut().uid = Some("uid-engine-test-again".to_owned());
                put(&mut w.deployments, again);
            }),
            "ok",
            "ok",
            "ok",
        ),
        (
            "bob's engine made again at another label",
            None,
            Box::new(|w| {
                let mut again = deployment(DEPLOYMENT, NODE, &["finance", "legal"]);
                again.meta_mut().uid = Some("uid-engine-test-again".to_owned());
                put(&mut w.deployments, again);
            }),
            "request_cut",
            "deployment_serves_other_label",
            "ok",
        ),
        (
            "bob's engine deleted",
            None,
            Box::new(|w| {
                remove(&mut w.deployments, deployment(DEPLOYMENT, NODE, &["finance"]));
            }),
            "ok",
            "unknown_deployment",
            "ok",
        ),
        (
            "bob's node not ready",
            None,
            Box::new(|w| put(&mut w.nodes, node(NODE, "uid-node-a", false, false))),
            "ok",
            "node_not_ready",
            "ok",
        ),
        (
            "bob's node cordoned",
            None,
            Box::new(|w| put(&mut w.nodes, node(NODE, "uid-node-a", true, true))),
            "ok",
            "node_not_ready",
            "ok",
        ),
        (
            "bob's node deleted",
            None,
            Box::new(|w| remove(&mut w.nodes, node(NODE, "uid-node-a", true, false))),
            "ok",
            "node_not_ready",
            "ok",
        ),
        // Without a host kind, a Node's identity carries no trust, and its deletion ends its pods.
        (
            "bob's node made again",
            None,
            Box::new(|w| put(&mut w.nodes, node(NODE, "uid-node-a-again", true, false))),
            "ok",
            "ok",
            "ok",
        ),
        (
            "the model made again",
            None,
            Box::new(|w| {
                let mut again = model("qwen3", MODEL, &["finance", "legal"]);
                again.meta_mut().uid = Some("uid-qwen3-again".to_owned());
                put(&mut w.models, again);
            }),
            "ok",
            "ok",
            "ok",
        ),
        (
            "the model made again with narrower approvals",
            None,
            Box::new(|w| {
                let mut again = model("qwen3", MODEL, &["legal"]);
                again.meta_mut().uid = Some("uid-qwen3-again".to_owned());
                put(&mut w.models, again);
            }),
            "deployment_serves_other_label",
            "no_deployment_for_label",
            "deployment_serves_other_label",
        ),
        (
            "the model deleted",
            None,
            Box::new(|w| remove(&mut w.models, model("qwen3", MODEL, &["finance", "legal"]))),
            "ok",
            "no_deployment_for_label",
            "ok",
        ),
        (
            "the model made again narrower, behind an older Model of its served name",
            None,
            Box::new(|w| {
                let at = |s: i64| Some(Time(Timestamp::from_second(s).unwrap()));
                let mut copy = model("qwen3-copy", MODEL, &["finance", "legal"]);
                copy.meta_mut().creation_timestamp = at(2_000);
                put(&mut w.models, copy);
                let mut again = model("qwen3", MODEL, &["legal"]);
                again.meta_mut().uid = Some("uid-qwen3-again".to_owned());
                again.meta_mut().creation_timestamp = at(3_000);
                put(&mut w.models, again);
            }),
            "deployment_serves_other_label",
            "no_deployment_for_label",
            "deployment_serves_other_label",
        ),
        (
            "bob's engine deleted, then the model made again narrower",
            None,
            Box::new(|w| {
                remove(&mut w.deployments, deployment(DEPLOYMENT, NODE, &["finance"]));
                let mut again = model("qwen3", MODEL, &["legal"]);
                again.meta_mut().uid = Some("uid-qwen3-again".to_owned());
                put(&mut w.models, again);
            }),
            "deployment_serves_other_label",
            "no_deployment_for_label",
            "deployment_serves_other_label",
        ),
        (
            "bob's host-kind node made again by its kubelet, without its labels",
            Some(Box::new(|w| {
                let mut placed = deployment(DEPLOYMENT, NODE, &["finance"]);
                placed.spec.host_kind = Some("cpu".to_owned());
                put(&mut w.deployments, placed);
                put(&mut w.nodes, labeled(&[(HOST_KIND_LABEL, "cpu"), FINANCE_TAG]));
            })),
            Box::new(|w| {
                remove(&mut w.nodes, labeled(&[(HOST_KIND_LABEL, "cpu"), FINANCE_TAG]));
                put(&mut w.nodes, node(NODE, "uid-node-a-again", true, false));
            }),
            "node_not_trusted",
            "node_not_trusted",
            "ok",
        ),
    ];
    let mut wrong = Vec::new();
    for (what, before, change, bobs_end, bobs_next, alices_end) in rows {
        let mut world = World::new();
        if let Some(before) = before {
            before(&mut world);
        }
        let bobs_request = started(&world, "key-b", DEPLOYMENT);
        let alices_request = started(&world, "key-a", OTHER_DEPLOYMENT);
        change(&mut world);
        let end = |key: &str, request| outcome(world.control.complete_request(&key_hash(key), request, Answer::Held));
        let got = [
            end("key-b", bobs_request),
            next_on(&world, "key-b", DEPLOYMENT),
            end("key-a", alices_request),
        ];
        if got != [bobs_end, bobs_next, alices_end] {
            wrong.push(format!("{what}: bob's end, bob's next, and alice's end were {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_session_has_exactly_one_owner_and_it_is_a_user() {
    let mut world = World::new();
    let alice = user("alice", &["finance", "legal"]);
    let bob = user("bob", &["finance"]);
    let mut two_owners = session("key-a", &alice, &["finance"]);
    two_owners
        .meta_mut()
        .owner_references
        .as_mut()
        .unwrap()
        .extend(bob.owner_ref(&()));
    put(&mut world.sessions, two_owners);
    let mut not_a_user = session("key-b", &bob, &["finance"]);
    not_a_user.meta_mut().owner_references.as_mut().unwrap()[0].kind = "Model".to_owned();
    put(&mut world.sessions, not_a_user);

    for key in ["key-a", "key-b"] {
        assert_eq!(code(world.control.check_key(&key_hash(key))), ErrorCode::InvalidApiKey);
    }
}

#[tokio::test]
async fn an_engines_label_is_its_trusted_tags_within_its_models_approval() {
    let mut world = World::new();
    let alice = user("alice", &["finance", "legal"]);
    put(&mut world.sessions, session("key-l", &alice, &["legal"]));
    put(&mut world.deployments, deployment(DEPLOYMENT, NODE, &["legal"]));
    let legal = started(&world, "key-l", DEPLOYMENT);

    put(&mut world.models, model("qwen3", MODEL, &["finance"]));

    assert_eq!(
        denial(world.control.complete_request(&key_hash("key-l"), legal, Answer::Held)),
        Denial::DeploymentServesOtherLabel
    );
    assert_eq!(
        denial(world.control.open_request(
            &key_hash("key-l"),
            TraceId::random(),
            Some(&name(MODEL)),
            None,
            Class::default()
        )),
        Denial::NoDeploymentForLabel {
            model: MODEL.to_owned()
        }
    );
    let request = world
        .control
        .open_request(&key_hash("key-l"), TraceId::random(), None, None, Class::default())
        .unwrap();
    assert_eq!(
        (request.candidates.as_slice(), request.unready.as_slice()),
        (&[][..], &[][..]),
        "automatic routing finds nothing at the label, and isn't refused"
    );
    assert_eq!(
        denial(
            world
                .control
                .dispatch(&key_hash("key-l"), request.request, &name(DEPLOYMENT))
        ),
        Denial::DeploymentServesOtherLabel
    );
}

#[tokio::test]
async fn a_session_goes_only_to_an_engine_of_exactly_its_label() {
    let mut world = World::new();
    put(
        &mut world.deployments,
        deployment(OTHER_DEPLOYMENT, OTHER_NODE, &["finance", "legal"]),
    );
    put(&mut world.deployments, deployment("engine-public", NODE, &[]));
    put(&mut world.endpoint_slices, endpoint_slice("engine-public", NODE, true));
    world.register(&[DEPLOYMENT, OTHER_DEPLOYMENT, "engine-public"]);
    let alice = user("alice", &["finance", "legal"]);
    put(&mut world.sessions, session("key-p", &alice, &[]));

    let candidates = |key: &str| -> Vec<String> {
        let opened = world
            .control
            .open_request(&key_hash(key), TraceId::random(), None, None, Class::default())
            .unwrap();
        opened.candidates.into_iter().map(|c| c.deployment).collect()
    };
    assert_eq!(candidates("key-a"), [DEPLOYMENT]);
    assert_eq!(candidates("key-p"), ["engine-public"]);
    for (key, elsewhere) in [
        ("key-a", OTHER_DEPLOYMENT),
        ("key-a", "engine-public"),
        ("key-p", DEPLOYMENT),
    ] {
        let request = world
            .control
            .open_request(&key_hash(key), TraceId::random(), None, None, Class::default())
            .unwrap()
            .request;
        assert_eq!(
            denial(world.control.dispatch(&key_hash(key), request, &name(elsewhere))),
            Denial::DeploymentServesOtherLabel,
            "{key} on {elsewhere}"
        );
    }
    started(&world, "key-a", DEPLOYMENT);
}

#[tokio::test]
async fn an_engine_takes_work_only_with_a_ready_endpoint_on_its_own_node() {
    let mut world = World::new();
    remove(
        &mut world.endpoint_slices,
        endpoint_slice(OTHER_DEPLOYMENT, OTHER_NODE, true),
    );

    for slice in [
        endpoint_slice(DEPLOYMENT, NODE, false),
        endpoint_slice(DEPLOYMENT, OTHER_NODE, true),
    ] {
        put(&mut world.endpoint_slices, slice);
        let refused = world
            .control
            .open_request(
                &key_hash("key-a"),
                TraceId::random(),
                Some(&name(MODEL)),
                None,
                Class::default(),
            )
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::NotReady);
        assert_eq!(refused.unready, [OTHER_DEPLOYMENT, DEPLOYMENT]);
        let request = world
            .control
            .open_request(&key_hash("key-a"), TraceId::random(), None, None, Class::default())
            .unwrap();
        assert_eq!(request.candidates, []);
        assert_eq!(
            request.unready,
            [OTHER_DEPLOYMENT, DEPLOYMENT],
            "nothing is ready, rather than nothing at the label"
        );
        let refused = world
            .control
            .dispatch(&key_hash("key-a"), request.request, &name(DEPLOYMENT));
        assert_eq!(refused.clone().unwrap_err().code, ErrorCode::NotReady);
        assert_eq!(
            denial(refused),
            Denial::DeploymentNotReady {
                deployment: DEPLOYMENT.to_owned()
            }
        );
    }

    put(&mut world.endpoint_slices, endpoint_slice(DEPLOYMENT, NODE, true));
    let candidates: Vec<(String, String)> = world
        .control
        .open_request(&key_hash("key-a"), TraceId::random(), None, None, Class::default())
        .unwrap()
        .candidates
        .into_iter()
        .map(|c| (c.deployment, c.endpoint))
        .collect();
    assert_eq!(candidates, [(DEPLOYMENT.to_owned(), "10.42.0.17:13305".to_owned())]);
}

#[tokio::test]
async fn the_gateway_dials_the_endpoints_port_named_http() {
    let mut world = World::new();
    let endpoint = |world: &World| {
        world
            .control
            .engine_endpoints()
            .unwrap()
            .into_iter()
            .find(|(engine, _)| engine == DEPLOYMENT)
            .map(|(_, endpoint)| endpoint)
    };
    let port = |name: Option<&str>, port| EndpointPort {
        name: name.map(str::to_owned),
        port: Some(port),
        ..EndpointPort::default()
    };
    let cases = [
        (
            vec![port(Some("metrics"), 9090), port(Some("http"), 13305)],
            "IPv4",
            "10.42.0.17",
            Some("10.42.0.17:13305"),
        ),
        (vec![port(None, 8080)], "IPv4", "10.42.0.17", None),
        (
            vec![port(Some("http"), 13305)],
            "IPv6",
            "fd00::17",
            Some("[fd00::17]:13305"),
        ),
        (vec![port(Some("a"), 1), port(Some("b"), 2)], "IPv4", "10.42.0.17", None),
        (vec![], "IPv4", "10.42.0.17", None),
    ];
    for (ports, family, address, expected) in cases {
        let mut slice = endpoint_slice(DEPLOYMENT, NODE, true);
        slice.ports = Some(ports);
        slice.address_type = family.to_owned();
        for e in slice.endpoints.iter_mut().flatten() {
            e.addresses = vec![address.to_owned()];
        }
        put(&mut world.endpoint_slices, slice);
        assert_eq!(endpoint(&world).as_deref(), expected, "{family} {address}");
    }
}

#[tokio::test]
async fn an_engine_whose_service_also_reaches_another_node_takes_no_work() {
    let mut world = World::new();
    remove(
        &mut world.deployments,
        deployment(OTHER_DEPLOYMENT, OTHER_NODE, &["finance"]),
    );
    let opened = world
        .control
        .open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name(MODEL)),
            None,
            Class::default(),
        )
        .unwrap();
    // Another writer's slice, whose endpoint's readiness is unset, as kube-proxy routes over it.
    let mut elsewhere = endpoint_slice(DEPLOYMENT, OTHER_NODE, true);
    elsewhere.metadata.name = Some(format!("{DEPLOYMENT}-fghij"));
    for endpoint in elsewhere.endpoints.iter_mut().flatten() {
        endpoint.conditions = None;
    }
    put(&mut world.endpoint_slices, elsewhere.clone());
    assert_eq!(
        world.control.conditions(&deployment(DEPLOYMENT, NODE, &["finance"]))[1].2,
        "EndpointOnOtherNode"
    );

    assert_eq!(
        denial(
            world
                .control
                .dispatch(&key_hash("key-a"), opened.request, &name(DEPLOYMENT))
        ),
        Denial::DeploymentNotReady {
            deployment: DEPLOYMENT.to_owned()
        }
    );
    let refused = world
        .control
        .open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name(MODEL)),
            None,
            Class::default(),
        )
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::NotReady);
    assert_eq!(refused.unready, [DEPLOYMENT]);

    remove(&mut world.endpoint_slices, elsewhere);
    let candidates = world
        .control
        .open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name(MODEL)),
            None,
            Class::default(),
        )
        .unwrap()
        .candidates;
    assert_eq!(candidates.len(), 1);
}

#[tokio::test]
async fn an_endpoint_whose_readiness_is_unset_counts_as_ready() {
    let mut world = World::new();
    let mut unset = endpoint_slice(DEPLOYMENT, OTHER_NODE, true);
    unset.metadata.name = Some(format!("{DEPLOYMENT}-fghij"));
    for endpoint in unset.endpoints.iter_mut().flatten() {
        endpoint.conditions = None;
    }
    put(&mut world.endpoint_slices, unset);

    let opened = world
        .control
        .open_request(&key_hash("key-a"), TraceId::random(), None, None, Class::default())
        .unwrap();
    assert_eq!(opened.unready, [DEPLOYMENT]);
}

#[tokio::test]
async fn dispatch_returns_the_endpoint_it_authorized_not_the_one_seen_at_opening() {
    let mut world = World::new();
    let opened = world
        .control
        .open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name(MODEL)),
            None,
            Class::default(),
        )
        .unwrap();
    let seen = opened.candidates.iter().find(|c| c.deployment == DEPLOYMENT);
    assert_eq!(seen.unwrap().endpoint, "10.42.0.17:13305");

    let mut moved = deployment(DEPLOYMENT, NODE, &["finance"]);
    moved.metadata.uid = Some("uid-engine-test-again".to_owned());
    moved.spec.engine_service_name = "engine-moved".to_owned();
    put(&mut world.deployments, moved);
    let mut slice = endpoint_slice("engine-moved", NODE, true);
    for e in slice.endpoints.iter_mut().flatten() {
        e.addresses = vec!["10.42.1.9".to_owned()];
    }
    put(&mut world.endpoint_slices, slice);
    world.control.registrations([(
        "10.42.1.9:13305".to_owned(),
        Some(BTreeSet::from([DEPLOYMENT.to_owned()])),
    )]);

    let authorized = world
        .control
        .dispatch(&key_hash("key-a"), opened.request, &name(DEPLOYMENT))
        .unwrap();
    assert_eq!(authorized.endpoint, "10.42.1.9:13305");
}

const FINANCE_TAG: (&str, &str) = ("node-restriction.kubernetes.io/l8s-tag-finance", "true");

/// Node-a, Ready, with `labels`.
fn labeled(labels: &[(&str, &str)]) -> k8s_openapi::api::core::v1::Node {
    let mut labeled = node(NODE, "uid-node-a", true, false);
    labeled.meta_mut().labels = Some(labels.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect());
    labeled
}

#[tokio::test]
async fn an_engine_placed_by_host_labels_serves_only_while_its_node_carries_them() {
    const KIND: (&str, &str) = (HOST_KIND_LABEL, "cpu");
    const FINANCE: (&str, &str) = ("node-restriction.kubernetes.io/l8s-tag-finance", "true");
    let mut world = World::new();
    let mut placed = deployment(DEPLOYMENT, NODE, &["finance"]);
    placed.spec.host_kind = Some("cpu".to_owned());
    put(&mut world.deployments, placed);
    let candidates = |world: &World| -> Vec<String> {
        world
            .control
            .open_request(
                &key_hash("key-a"),
                TraceId::random(),
                Some(&name(MODEL)),
                None,
                Class::default(),
            )
            .unwrap()
            .candidates
            .into_iter()
            .map(|c| c.deployment)
            .collect()
    };

    for labels in [
        &[][..],
        &[KIND][..],
        &[FINANCE][..],
        &[(HOST_KIND_LABEL, "gpu"), FINANCE][..],
        &[KIND, (FINANCE.0, "yes")][..],
    ] {
        put(&mut world.nodes, labeled(labels));
        assert_eq!(candidates(&world), [OTHER_DEPLOYMENT], "{labels:?}");
    }

    put(&mut world.nodes, labeled(&[KIND, FINANCE]));
    assert_eq!(candidates(&world), [OTHER_DEPLOYMENT, DEPLOYMENT]);
    let streaming = started(&world, "key-a", DEPLOYMENT);

    // A cluster admin removes the tag: new work goes elsewhere, and the started request is cut,
    // as a retag cuts it.
    put(&mut world.nodes, labeled(&[KIND]));
    assert_eq!(candidates(&world), [OTHER_DEPLOYMENT]);
    let next = world
        .control
        .open_request(&key_hash("key-a"), TraceId::random(), None, None, Class::default())
        .unwrap()
        .request;
    let refused = world.control.dispatch(&key_hash("key-a"), next, &name(DEPLOYMENT));
    assert_eq!(refused.clone().unwrap_err().code, ErrorCode::Denied);
    let untrusted = Denial::NodeNotTrusted { node: NODE.to_owned() };
    assert_eq!(denial(refused), untrusted);
    assert_eq!(
        denial(
            world
                .control
                .complete_request(&key_hash("key-a"), streaming, Answer::Sent)
        ),
        untrusted
    );

    // The same name joined again, by someone holding a join token, carries no admin's label.
    remove(&mut world.nodes, labeled(&[KIND, FINANCE]));
    put(&mut world.nodes, node(NODE, "uid-node-a-again", true, false));
    assert_eq!(candidates(&world), [OTHER_DEPLOYMENT]);
}

#[tokio::test]
async fn a_host_losing_a_tag_cuts_its_open_answers_even_once_its_engine_is_removed() {
    const KIND: (&str, &str) = (HOST_KIND_LABEL, "cpu");
    const FINANCE: (&str, &str) = ("node-restriction.kubernetes.io/l8s-tag-finance", "true");
    let mut world = World::new();
    let mut placed = deployment(DEPLOYMENT, NODE, &["finance"]);
    placed.spec.host_kind = Some("cpu".to_owned());
    put(&mut world.deployments, placed.clone());
    put(&mut world.nodes, labeled(&[KIND, FINANCE]));
    let streaming = started(&world, "key-a", DEPLOYMENT);

    // The upgrade that follows the admin's change removes the engine, which alone lets open
    // answers finish; the Node's lost tag must still cut them.
    remove(&mut world.deployments, placed);
    put(&mut world.nodes, labeled(&[KIND]));
    assert_eq!(
        denial(
            world
                .control
                .complete_request(&key_hash("key-a"), streaming, Answer::Sent)
        ),
        Denial::NodeNotTrusted { node: NODE.to_owned() }
    );
}

#[tokio::test]
async fn an_engine_not_placed_by_host_labels_ignores_its_nodes_labels() {
    let mut world = World::new();
    put(&mut world.nodes, labeled(&[(HOST_KIND_LABEL, "cpu")]));
    started(&world, "key-a", DEPLOYMENT);
}

#[tokio::test]
async fn only_the_oldest_model_of_a_name_is_served() {
    let mut world = World::new();
    put(&mut world.models, model("qwen3-copy", MODEL, &["finance", "legal"]));
    let mut copy = deployment("engine-copy", NODE, &["finance"]);
    copy.spec.model_name = "qwen3-copy".to_owned();
    put(&mut world.deployments, copy);
    put(&mut world.endpoint_slices, endpoint_slice("engine-copy", NODE, true));

    let request = world
        .control
        .open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name(MODEL)),
            None,
            Class::default(),
        )
        .unwrap();
    let candidates: Vec<&str> = request.candidates.iter().map(|c| c.deployment.as_str()).collect();
    assert_eq!(candidates, [OTHER_DEPLOYMENT, DEPLOYMENT]);
    assert_eq!(
        denial(
            world
                .control
                .dispatch(&key_hash("key-a"), request.request, &name("engine-copy"))
        ),
        Denial::UnknownDeployment
    );
}

#[tokio::test]
async fn listing_models_reads_eligibility() {
    let mut world = World::new();
    put(&mut world.models, model("other", "Other-GGUF", &["legal"]));
    let mut serving_other = deployment("engine-legal", NODE, &["legal"]);
    serving_other.spec.model_name = "other".to_owned();
    put(&mut world.deployments, serving_other);
    put(&mut world.endpoint_slices, endpoint_slice("engine-legal", NODE, true));
    world.register(&[DEPLOYMENT, OTHER_DEPLOYMENT, "engine-legal"]);
    let alice = user("alice", &["finance", "legal"]);
    put(&mut world.sessions, session("key-l", &alice, &["legal"]));

    let finance = world
        .control
        .list_models(&key_hash("key-a"), TraceId::random())
        .unwrap();
    let legal = world
        .control
        .list_models(&key_hash("key-l"), TraceId::random())
        .unwrap();

    assert_eq!(
        finance.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        [MODEL]
    );
    assert_eq!(
        legal.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        ["Other-GGUF"]
    );
    assert_eq!(legal.session, "session-key-l");
    assert_eq!((world.control.users(), world.control.sessions()), (Some(2), Some(3)));
}

#[tokio::test]
async fn a_request_ends_whatever_has_become_of_its_session() {
    let mut world = World::new();
    let bobs = started(&world, "key-b", DEPLOYMENT);
    remove(
        &mut world.sessions,
        session("key-b", &user("bob", &["finance"]), &["finance"]),
    );
    assert_eq!(
        denial(world.control.complete_request(&key_hash("key-b"), bobs, Answer::Held)),
        Denial::SessionClosed,
        "it reports that the session can't use it, and ends it"
    );

    let completing = started(&world, "key-a", DEPLOYMENT);
    let failing = world
        .control
        .open_request(&key_hash("key-a"), TraceId::random(), None, None, Class::default())
        .unwrap()
        .request;
    let mut expired = session("key-a", &user("alice", &["finance", "legal"]), &["finance"]);
    expired.spec.expiration_time = Time(Timestamp::now() - SignedDuration::from_secs(1));
    put(&mut world.sessions, expired);
    assert_eq!(
        denial(
            world
                .control
                .complete_request(&key_hash("key-a"), completing, Answer::Held)
        ),
        Denial::SessionExpired
    );
    world.control.fail_request(&key_hash("key-a"), failing, None).unwrap();

    for (key, ended) in [("key-b", bobs), ("key-a", completing), ("key-a", failing)] {
        assert_eq!(
            denial(world.control.fail_request(&key_hash(key), ended, None)),
            Denial::UnknownRequest,
            "request {ended} ended once"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_ends_while_a_watch_is_stale() {
    let world = World::new();
    let completing = started(&world, "key-a", DEPLOYMENT);
    let failing = world
        .control
        .open_request(&key_hash("key-b"), TraceId::random(), None, None, Class::default())
        .unwrap()
        .request;

    world.control.observe::<User>(&Err(watcher::Error::NoResourceVersion));
    tokio::time::advance(STALE_AFTER).await;
    assert_eq!(
        denial(
            world
                .control
                .complete_request(&key_hash("key-a"), completing, Answer::Held)
        ),
        Denial::WatchFailing
    );
    world.control.fail_request(&key_hash("key-b"), failing, None).unwrap();

    for (key, ended) in [("key-a", completing), ("key-b", failing)] {
        assert_eq!(
            denial(world.control.fail_request(&key_hash(key), ended, None)),
            Denial::UnknownRequest
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_watch_failing_past_stale_after_stops_decisions() {
    let world = World::new();

    world.control.observe::<User>(&Err(watcher::Error::NoResourceVersion));
    tokio::time::advance(STALE_AFTER.saturating_sub(Duration::from_secs(1))).await;
    world.control.check_key(&key_hash("key-a")).unwrap();

    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(
        code(world.control.check_key(&key_hash("key-a"))),
        ErrorCode::Unavailable
    );
    assert_eq!(world.control.users(), None);

    // A new watch lists everything again, and only its end shows the watch works.
    world.control.observe::<User>(&Ok(watcher::Event::Init));
    world
        .control
        .observe(&Ok(watcher::Event::InitApply(user("alice", &["finance", "legal"]))));
    assert_eq!(
        code(world.control.check_key(&key_hash("key-a"))),
        ErrorCode::Unavailable
    );
    world.control.observe::<User>(&Ok(watcher::Event::InitDone));
    world.control.check_key(&key_hash("key-a")).unwrap();
}

#[tokio::test(start_paused = true)]
async fn lists_that_keep_failing_keep_the_first_failures_clock() {
    let world = World::new();

    // A failed list sends kube's watcher back to `Init` without reaching the API server.
    for _ in 0..3 {
        world.control.observe::<User>(&Err(watcher::Error::NoResourceVersion));
        world.control.observe::<User>(&Ok(watcher::Event::Init));
        tokio::time::advance(STALE_AFTER / 2).await;
    }

    assert_eq!(
        code(world.control.check_key(&key_hash("key-a"))),
        ErrorCode::Unavailable
    );
}

#[tokio::test]
async fn nothing_is_decided_before_every_cache_has_listed() {
    let unreachable = Config::new("http://127.0.0.1:1".parse().unwrap());
    let (control, _running) = Control::start(unreachable, NAMESPACE, DEFAULT_MAX_SESSION_LIFETIME, None, None).unwrap();

    assert_eq!(code(control.check_key(&key_hash("key-a"))), ErrorCode::Unavailable);
    assert_eq!(
        code(control.open_request(&key_hash("key-a"), TraceId::random(), None, None, Class::default())),
        ErrorCode::Unavailable
    );
    assert_eq!((control.users(), control.sessions()), (None, None));
}

/// The engines key-a may use for `MODEL`: those that take work, and those held back.
fn engines_for(world: &World) -> (Vec<String>, Vec<String>) {
    let opened = world
        .control
        .open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name(MODEL)),
            None,
            Class::default(),
        )
        .unwrap();
    let mut candidates: Vec<String> = opened.candidates.iter().map(|c| c.deployment.clone()).collect();
    candidates.sort();
    (candidates, opened.unready)
}

#[tokio::test]
async fn an_engine_its_lemonade_hasnt_loaded_waits_while_the_pod_is_short_of_memory() {
    let world = World::new();
    world.register(&[DEPLOYMENT, OTHER_DEPLOYMENT]);
    let listed = BTreeSet::from([DEPLOYMENT.to_owned(), OTHER_DEPLOYMENT.to_owned()]);
    // A rollback adds back an engine whose registration Lemonade kept, while the pod is short.
    world
        .control
        .loads([(ENDPOINT.to_owned(), Some(BTreeSet::from([OTHER_DEPLOYMENT.to_owned()])))]);
    assert!(!world.control.memory_short(ENDPOINT_ADDRESS, true, &listed));
    assert_eq!(
        engines_for(&world),
        (vec![OTHER_DEPLOYMENT.to_owned()], vec![DEPLOYMENT.to_owned()]),
        "only the engine already loaded takes work"
    );
    world.control.memory_short(ENDPOINT_ADDRESS, false, &listed);
    let (candidates, unready) = engines_for(&world);
    assert_eq!(candidates, [OTHER_DEPLOYMENT, DEPLOYMENT]);
    assert_eq!(unready, Vec::<String>::new());
}

#[tokio::test]
async fn an_engine_whose_pod_kubernetes_wont_resize_says_why_until_a_resize_is_done() {
    let world = World::new();
    let listed = BTreeSet::from([DEPLOYMENT.to_owned(), OTHER_DEPLOYMENT.to_owned()]);
    world
        .control
        .loads([(ENDPOINT.to_owned(), Some(BTreeSet::from([OTHER_DEPLOYMENT.to_owned()])))]);
    world.control.memory_short(ENDPOINT_ADDRESS, true, &listed);
    let engine = deployment(DEPLOYMENT, NODE, &["finance"]);
    assert_eq!(world.control.conditions(&engine)[1].2, "WaitingForMemory");

    // As Kubernetes 1.37 refused agent-0's resize on a 16 GB runner.
    let refusal = "pods \"lemonade-a\" is forbidden: node didn't have enough allocatable resources: memory, requested: 41976594432, allocatable: 17592185856";
    world.control.resize_refused(ENDPOINT_ADDRESS, Some(refusal.to_owned()));
    assert_eq!(
        world.control.conditions(&engine)[1],
        (
            "Ready",
            false,
            "ResizeRefused",
            format!(
                "Kubernetes refused the Lemonade at {ENDPOINT} the memory its engines need, so it starts none it hasn't loaded: serve fewer engines on {NODE}, give them a smaller ctxSize, or lower engineParallel. It said: {refusal}"
            )
        )
    );
    assert_eq!(
        engines_for(&world),
        (vec![OTHER_DEPLOYMENT.to_owned()], vec![DEPLOYMENT.to_owned()]),
        "the engine already loaded still takes work"
    );
    // A new pod's registrar registers an engine only once the pod has the memory.
    world.register(&[OTHER_DEPLOYMENT]);
    assert_eq!(world.control.conditions(&engine)[1].2, "ResizeRefused");

    world.control.resize_refused(ENDPOINT_ADDRESS, None);
    assert_eq!(world.control.conditions(&engine)[1].2, "NotRegistered");
    world.register(&[DEPLOYMENT, OTHER_DEPLOYMENT]);
    world.control.memory_short(ENDPOINT_ADDRESS, false, &listed);
    assert_eq!(world.control.conditions(&engine)[1].2, "EngineReady");

    // A pod gone forgets its refusal.
    world.control.resize_refused(ENDPOINT_ADDRESS, Some(refusal.to_owned()));
    world.control.memory_short(ENDPOINT_ADDRESS, true, &listed);
    assert_eq!(world.control.conditions(&engine)[1].2, "ResizeRefused");
    world.control.lemonade_pods(BTreeSet::new());
    assert_eq!(world.control.conditions(&engine)[1].2, "EngineReady");
}

#[tokio::test]
async fn an_engine_whose_pod_resize_the_kubelet_defers_waits_for_memory_saying_why_until_it_clears() {
    let world = World::new();
    let listed = BTreeSet::from([DEPLOYMENT.to_owned(), OTHER_DEPLOYMENT.to_owned()]);
    world
        .control
        .loads([(ENDPOINT.to_owned(), Some(BTreeSet::from([OTHER_DEPLOYMENT.to_owned()])))]);
    world.control.memory_short(ENDPOINT_ADDRESS, true, &listed);
    let engine = deployment(DEPLOYMENT, NODE, &["finance"]);

    // As the kubelet deferred a 16 GB CI runner's resize, whose request held the node from every new pod.
    let deferral =
        "Node didn't have enough resource: memory, requested: 15164506112, used: 3032481792, capacity: 16760324096";
    world
        .control
        .resize_deferred(ENDPOINT_ADDRESS, Some(deferral.to_owned()));
    assert_eq!(
        world.control.conditions(&engine)[1],
        (
            "Ready",
            false,
            "WaitingForMemory",
            format!(
                "the kubelet deferred the memory the Lemonade at {ENDPOINT} needs for its engines, so control asked for its current memory again rather than hold {NODE}'s memory from other pods, and starts none it hasn't loaded; it asks again every 30 s: free memory on {NODE}, or serve fewer engines there. The kubelet said: {deferral}"
            )
        )
    );
    assert_eq!(
        engines_for(&world),
        (vec![OTHER_DEPLOYMENT.to_owned()], vec![DEPLOYMENT.to_owned()]),
        "the engine already loaded still takes work"
    );
    // The registrar registers an engine only once the pod has the memory, so one not yet registered says the same.
    world.register(&[OTHER_DEPLOYMENT]);
    assert_eq!(world.control.conditions(&engine)[1].2, "WaitingForMemory");

    world.control.resize_deferred(ENDPOINT_ADDRESS, None);
    assert_eq!(world.control.conditions(&engine)[1].2, "NotRegistered");
    world.register(&[DEPLOYMENT, OTHER_DEPLOYMENT]);
    world.control.memory_short(ENDPOINT_ADDRESS, false, &listed);
    assert_eq!(world.control.conditions(&engine)[1].2, "EngineReady");

    // A pod gone forgets its deferral.
    world
        .control
        .resize_deferred(ENDPOINT_ADDRESS, Some(deferral.to_owned()));
    world.control.memory_short(ENDPOINT_ADDRESS, true, &listed);
    assert_eq!(world.control.conditions(&engine)[1].2, "WaitingForMemory");
    world.control.lemonade_pods(BTreeSet::new());
    assert_eq!(world.control.conditions(&engine)[1].2, "EngineReady");
}

#[tokio::test]
async fn a_models_own_registration_loaded_by_a_direct_request_holds_back_no_engine() {
    let world = World::new();
    world.register(&[DEPLOYMENT, OTHER_DEPLOYMENT]);
    let listed = BTreeSet::from([DEPLOYMENT.to_owned(), OTHER_DEPLOYMENT.to_owned()]);
    // A request made to Lemonade directly, by the model's name, loaded its registration beside
    // one engine.
    world.control.loads([(
        ENDPOINT.to_owned(),
        Some(BTreeSet::from([OTHER_DEPLOYMENT.to_owned(), MODEL.to_owned()])),
    )]);
    assert!(!world.control.memory_short(ENDPOINT_ADDRESS, false, &listed));
    assert_eq!(
        engines_for(&world),
        (
            vec![OTHER_DEPLOYMENT.to_owned(), DEPLOYMENT.to_owned()],
            Vec::<String>::new()
        ),
        "the engine not yet loaded takes work too"
    );
}

#[tokio::test]
async fn an_engine_held_until_the_gateway_reads_its_lemonade_takes_work_as_soon_as_it_does() {
    let world = World::new();
    world.register(&[DEPLOYMENT, OTHER_DEPLOYMENT]);
    let listed = BTreeSet::from([DEPLOYMENT.to_owned(), OTHER_DEPLOYMENT.to_owned()]);
    world.control.lemonade_pods(BTreeSet::from([ENDPOINT.to_owned()]));
    // A new Lemonade pod with the memory its engines need, which the gateway hasn't read yet.
    assert!(world.control.memory_short(ENDPOINT_ADDRESS, false, &listed));
    assert_eq!(
        code(world.control.open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name(MODEL)),
            None,
            Class::default()
        )),
        ErrorCode::NotReady
    );
    // The gateway reads it, with nothing loaded; nothing else happens to the pod.
    world.control.loads([(ENDPOINT.to_owned(), Some(BTreeSet::new()))]);
    assert_eq!(
        engines_for(&world),
        (
            vec![OTHER_DEPLOYMENT.to_owned(), DEPLOYMENT.to_owned()],
            Vec::<String>::new()
        )
    );
}

#[tokio::test]
async fn an_engine_its_lemonade_no_longer_lists_takes_no_work_while_its_deployment_stands() {
    let world = World::new();
    world.register(&[DEPLOYMENT, OTHER_DEPLOYMENT]);
    world.control.loads([(ENDPOINT.to_owned(), Some(BTreeSet::new()))]);
    // An upgrade dropped OTHER_DEPLOYMENT from Lemonade's list, and hasn't yet deleted its
    // deployment; Lemonade keeps its registration, so the gateway would load it again.
    let listed = BTreeSet::from([DEPLOYMENT.to_owned()]);
    assert!(!world.control.memory_short(ENDPOINT_ADDRESS, false, &listed));
    assert_eq!(
        engines_for(&world),
        (vec![DEPLOYMENT.to_owned()], vec![OTHER_DEPLOYMENT.to_owned()]),
        "only the engine its Lemonade lists takes work"
    );
    assert!(
        world
            .control
            .ready_engines()
            .unwrap()
            .iter()
            .all(|(engine, _)| engine != OTHER_DEPLOYMENT),
        "and the gateway loads no other ahead"
    );
}

#[tokio::test]
async fn an_engine_a_rollback_lists_again_waits_while_lemonade_holds_one_the_list_dropped() {
    let world = World::new();
    world.register(&[DEPLOYMENT, OTHER_DEPLOYMENT]);
    let listed = BTreeSet::from([DEPLOYMENT.to_owned(), OTHER_DEPLOYMENT.to_owned()]);
    // The rollback lists both again, whose registrations Lemonade kept, while the engine that
    // replaced one still answers, though the pod has the memory the list needs.
    world.control.loads([(
        ENDPOINT.to_owned(),
        Some(BTreeSet::from([
            OTHER_DEPLOYMENT.to_owned(),
            "engine-replacement".to_owned(),
        ])),
    )]);
    assert!(world.control.memory_short(ENDPOINT_ADDRESS, false, &listed));
    assert_eq!(
        engines_for(&world),
        (vec![OTHER_DEPLOYMENT.to_owned()], vec![DEPLOYMENT.to_owned()]),
        "the engine not loaded waits for the dropped one to unload"
    );
    world
        .control
        .loads([(ENDPOINT.to_owned(), Some(BTreeSet::from([OTHER_DEPLOYMENT.to_owned()])))]);
    assert!(!world.control.memory_short(ENDPOINT_ADDRESS, false, &listed));
    let (candidates, unready) = engines_for(&world);
    assert_eq!(candidates, [OTHER_DEPLOYMENT, DEPLOYMENT]);
    assert_eq!(unready, Vec::<String>::new());
}

#[tokio::test]
async fn a_running_lemonade_s_loads_stand_through_an_unanswered_query_and_after_its_last_deployment_goes() {
    let mut world = World::new();
    let both = BTreeSet::from([DEPLOYMENT.to_owned(), OTHER_DEPLOYMENT.to_owned()]);
    // The upgrade's new list drops both.
    let listed = BTreeSet::new();
    world.control.lemonade_pods(BTreeSet::from([ENDPOINT.to_owned()]));
    world.control.loads([(ENDPOINT.to_owned(), Some(both.clone()))]);
    world.control.loads([(ENDPOINT.to_owned(), None)]);
    assert!(
        world.control.memory_short(ENDPOINT_ADDRESS, false, &listed),
        "a health query that failed forgets nothing"
    );

    // An upgrade deletes the engines' deployments while their answers run.
    remove(&mut world.deployments, deployment(DEPLOYMENT, NODE, &["finance"]));
    remove(
        &mut world.deployments,
        deployment(OTHER_DEPLOYMENT, OTHER_NODE, &["finance"]),
    );
    assert_eq!(
        world.control.lemonade_endpoints(),
        Some(BTreeSet::from([ENDPOINT.to_owned()])),
        "the gateway still asks the Lemonade that holds them"
    );
    world.control.loads([(ENDPOINT.to_owned(), Some(BTreeSet::new()))]);
    assert!(!world.control.memory_short(ENDPOINT_ADDRESS, false, &listed));

    // Once its pod is gone, an unanswered query forgets it, and what it holds is unknown again.
    world.control.loads([(ENDPOINT.to_owned(), Some(both.clone()))]);
    world.control.lemonade_pods(BTreeSet::new());
    world.control.loads([(ENDPOINT.to_owned(), None)]);
    assert!(world.control.memory_short(ENDPOINT_ADDRESS, false, &both));
}

#[tokio::test]
async fn a_restarted_gateway_asks_each_lemonade_pod_though_no_deployment_names_it() {
    let mut world = World::new();
    // A new gateway, which has read no loads yet, after the upgrade deleted every engine's deployment.
    remove(&mut world.deployments, deployment(DEPLOYMENT, NODE, &["finance"]));
    remove(
        &mut world.deployments,
        deployment(OTHER_DEPLOYMENT, OTHER_NODE, &["finance"]),
    );
    world.control.lemonade_pods(BTreeSet::from([ENDPOINT.to_owned()]));
    assert_eq!(
        world.control.lemonade_endpoints(),
        Some(BTreeSet::from([ENDPOINT.to_owned()]))
    );
    let listed = BTreeSet::from([DEPLOYMENT.to_owned()]);
    assert!(
        world.control.memory_short(ENDPOINT_ADDRESS, false, &listed),
        "what it holds is unknown until it answers"
    );
    world.control.loads([(ENDPOINT.to_owned(), None)]);
    assert!(world.control.memory_short(ENDPOINT_ADDRESS, false, &listed));
    world
        .control
        .loads([(ENDPOINT.to_owned(), Some(BTreeSet::from([DEPLOYMENT.to_owned()])))]);
    assert!(!world.control.memory_short(ENDPOINT_ADDRESS, false, &listed));
}

#[tokio::test]
async fn an_engine_takes_work_only_once_its_lemonade_has_registered_it() {
    let world = World::new();
    world.register(&[OTHER_DEPLOYMENT]);
    let opened = world
        .control
        .open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name(MODEL)),
            None,
            Class::default(),
        )
        .unwrap();
    let candidates: Vec<&str> = opened.candidates.iter().map(|c| c.deployment.as_str()).collect();
    assert_eq!(candidates, [OTHER_DEPLOYMENT]);
    assert_eq!(opened.unready, [DEPLOYMENT]);
    assert_eq!(
        denial(
            world
                .control
                .dispatch(&key_hash("key-a"), opened.request, &name(DEPLOYMENT))
        ),
        Denial::DeploymentNotReady {
            deployment: DEPLOYMENT.to_owned()
        }
    );

    world.control.registrations([(ENDPOINT.to_owned(), None)]);
    assert_eq!(
        world
            .control
            .open_request(
                &key_hash("key-a"),
                TraceId::random(),
                Some(&name(MODEL)),
                None,
                Class::default()
            )
            .unwrap()
            .unready,
        [DEPLOYMENT],
        "a Lemonade that didn't answer keeps what it last said"
    );
    world.control.registrations([]);
    assert_eq!(
        code(world.control.open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name(MODEL)),
            None,
            Class::default()
        )),
        ErrorCode::NotReady,
        "an endpoint left out is forgotten"
    );
    world.register(&[DEPLOYMENT, OTHER_DEPLOYMENT]);
    assert_eq!(
        world
            .control
            .open_request(
                &key_hash("key-a"),
                TraceId::random(),
                Some(&name(MODEL)),
                None,
                Class::default()
            )
            .unwrap()
            .unready,
        Vec::<String>::new()
    );
}

/// `deployment` labeled a version of the engine `engine`, as the chart labels each.
fn version_of(engine: &str, mut deployment: ModelDeployment) -> ModelDeployment {
    deployment
        .labels_mut()
        .insert("l8s.lemonade-server.ai/engine".to_owned(), engine.to_owned());
    deployment
}

/// Starts a request on `DEPLOYMENT`, a version of engine `finance`, then puts `replacement` and
/// deletes `DEPLOYMENT`, as Helm replaces a changed engine, and returns whether the request may
/// still complete.
fn after_replacement(replacement: ModelDeployment) -> Result<(), Denial> {
    let mut world = World::new();
    put(&mut world.models, model("other", "Other-GGUF", &["finance"]));
    put(
        &mut world.deployments,
        version_of("finance", deployment(DEPLOYMENT, NODE, &["finance"])),
    );
    let request = started(&world, "key-a", DEPLOYMENT);
    put(&mut world.deployments, replacement);
    remove(&mut world.deployments, deployment(DEPLOYMENT, NODE, &["finance"]));
    world
        .control
        .complete_request(&key_hash("key-a"), request, Answer::Held)
        .map_err(|refused| refused.denial.unwrap())
}

#[tokio::test]
async fn a_retagged_engine_cuts_its_open_answers_and_any_other_change_lets_them_finish() {
    let replacement = || version_of("finance", deployment("engine-test-changed", NODE, &["finance"]));
    let mut node = replacement();
    node.spec.node_name = OTHER_NODE.to_owned();
    let mut model = replacement();
    model.spec.model_name = "other".to_owned();
    let mut service = replacement();
    service.spec.engine_service_name = "engine-elsewhere".to_owned();
    let mut deleting = replacement();
    deleting.spec.trusted_for = vec!["legal".to_owned()];
    deleting.meta_mut().deletion_timestamp = Some(Time(Timestamp::now()));
    let another = version_of("legal", deployment("engine-legal", NODE, &["legal"]));
    for (shown, other) in [
        ("context", replacement()),
        ("node", node),
        ("model", model),
        ("service", service),
        ("label, being deleted", deleting),
        ("engine, of another label", another),
    ] {
        assert_eq!(
            after_replacement(other),
            Ok(()),
            "a new version of another {shown} drains the old one"
        );
    }

    let mut retagged = replacement();
    retagged.spec.trusted_for = vec!["finance".to_owned(), "legal".to_owned()];
    assert_eq!(after_replacement(retagged), Err(Denial::RequestCut));
}

/// A replica model, `Qwen3-0.6B-Replica`, approved for finance, and its engine on node-a,
/// `engine-replica`, whose Service has a ready endpoint there, serving one request at a time.
fn with_replica(world: &mut World) {
    let mut replica = model("replica", "Qwen3-0.6B-Replica", &["finance"]);
    replica.spec.engine = EngineKind::Replica;
    replica.spec.routes = Some(vec!["/v1/chat/completions".to_owned()]);
    put(&mut world.models, replica);
    let mut engine = deployment("engine-replica", NODE, &["finance"]);
    "replica".clone_into(&mut engine.spec.model_name);
    engine.spec.slots = Some(1);
    put(&mut world.deployments, engine);
    put(&mut world.endpoint_slices, endpoint_slice("engine-replica", NODE, true));
}

/// The candidates a request of `key` for `model` opens with.
fn engines_for_key(world: &World, key: &str, model: &str) -> Vec<control::Candidate> {
    world
        .control
        .open_request(
            &key_hash(key),
            TraceId::random(),
            Some(&name(model)),
            None,
            Class::default(),
        )
        .unwrap()
        .candidates
}

#[tokio::test]
async fn a_replica_engine_is_ready_by_its_endpoint_alone_and_no_lemonade_is_asked_of_it() {
    let mut world = World::new();
    with_replica(&mut world);
    // No Lemonade has registered it, and none ever will.
    let opened = world
        .control
        .open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name("Qwen3-0.6B-Replica")),
            None,
            Class::default(),
        )
        .unwrap();
    let ready: Vec<_> = opened
        .candidates
        .iter()
        .map(|c| (c.deployment.as_str(), c.endpoint.as_str(), c.replica, c.slots))
        .collect();
    assert_eq!(ready, [("engine-replica", ENDPOINT, true, Some(1))]);

    // A Lemonade engine still waits for its Lemonade's registration.
    world.register(&[OTHER_DEPLOYMENT]);
    assert_eq!(
        engines_for(&world),
        (vec![OTHER_DEPLOYMENT.to_owned()], vec![DEPLOYMENT.to_owned()])
    );
    let lemonade = &engines_for_key(&world, "key-a", MODEL)[0];
    assert_eq!((lemonade.replica, lemonade.slots), (false, None));

    // The gateway asks no Lemonade about a replica, loads it through none, and reads no metrics of
    // Lemonade's from its Service.
    let control = &world.control;
    assert!(
        control
            .ready_engines()
            .unwrap()
            .iter()
            .all(|(engine, _)| engine != "engine-replica")
    );
    assert!(
        control
            .engine_endpoints()
            .unwrap()
            .iter()
            .all(|(engine, _)| engine != "engine-replica")
    );
    assert!(!control.engine_services().unwrap().contains_key("engine-replica"));

    // Its own readiness still decides.
    put(
        &mut world.endpoint_slices,
        endpoint_slice("engine-replica", NODE, false),
    );
    assert_eq!(
        code(world.control.open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name("Qwen3-0.6B-Replica")),
            None,
            Class::default()
        )),
        ErrorCode::NotReady
    );
}

#[tokio::test]
async fn a_route_a_replica_model_s_engines_don_t_serve_is_refused_ready_or_not() {
    let mut world = World::new();
    with_replica(&mut world);
    let replica = name("Qwen3-0.6B-Replica");
    let served = || {
        world
            .control
            .open_request(
                &key_hash("key-a"),
                TraceId::random(),
                Some(&replica),
                Some("/v1/chat/completions"),
                Class::default(),
            )
            .map(|opened| opened.candidates.len())
    };
    assert_eq!(served(), Ok(1));
    let refused = || {
        denial(world.control.open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&replica),
            Some("/v1/messages"),
            Class::default(),
        ))
    };
    let expected = Denial::RouteNotServed {
        model: "Qwen3-0.6B-Replica".to_owned(),
        route: "/v1/messages".to_owned(),
        served: vec!["/v1/chat/completions".to_owned()],
    };
    assert_eq!(refused(), expected);
    // Not a wait for an engine to be ready: the route stays unserved.
    put(
        &mut world.endpoint_slices,
        endpoint_slice("engine-replica", NODE, false),
    );
    assert_eq!(refused(), expected);
    // A Lemonade model serves every route.
    assert!(
        world
            .control
            .open_request(
                &key_hash("key-a"),
                TraceId::random(),
                Some(&name(MODEL)),
                Some("/v1/messages"),
                Class::default()
            )
            .is_ok()
    );
}

#[tokio::test]
async fn a_request_waiting_for_a_replica_whose_model_stops_serving_its_route_is_refused_at_dispatch() {
    let mut world = World::new();
    with_replica(&mut world);
    let opened = world
        .control
        .open_request(
            &key_hash("key-a"),
            TraceId::random(),
            Some(&name("Qwen3-0.6B-Replica")),
            Some("/v1/chat/completions"),
            Class::default(),
        )
        .unwrap();
    // An upgrade changes the model's routes while the request waits for a slot.
    let mut replica = model("replica", "Qwen3-0.6B-Replica", &["finance"]);
    replica.spec.engine = EngineKind::Replica;
    replica.spec.routes = Some(vec!["/v1/embeddings".to_owned()]);
    put(&mut world.models, replica);
    assert_eq!(
        denial(
            world
                .control
                .dispatch(&key_hash("key-a"), opened.request, &name("engine-replica"))
        ),
        Denial::RouteNotServed {
            model: "Qwen3-0.6B-Replica".to_owned(),
            route: "/v1/chat/completions".to_owned(),
            served: vec!["/v1/embeddings".to_owned()],
        }
    );
}

#[tokio::test]
async fn a_request_taken_off_its_engine_is_dispatched_again_and_only_by_its_own_key() {
    let world = World::new();
    let (control, own, other) = (&world.control, key_hash("key-a"), key_hash("key-b"));
    let request = control
        .open_request(&own, TraceId::random(), None, None, Class::default())
        .unwrap()
        .request;
    let dispatch = || control.dispatch(&own, request, &name(DEPLOYMENT));
    assert_eq!(
        denial(control.requeue_request(&own, request)),
        Denial::RequestNotStarted
    );
    dispatch().unwrap();
    assert_eq!(denial(control.requeue_request(&other, request)), Denial::UnknownRequest);
    assert_eq!(denial(dispatch()), Denial::RequestNotUnstarted);
    control.requeue_request(&own, request).unwrap();
    dispatch().unwrap();
}

#[tokio::test]
async fn a_requeued_request_goes_again_only_where_its_key_may_and_not_once_its_session_closes() {
    let mut world = World::new();
    put(&mut world.models, model("other", "Other-GGUF", &["finance"]));
    let mut serving_other = deployment("engine-other-model", NODE, &["finance"]);
    serving_other.spec.model_name = "other".to_owned();
    put(&mut world.deployments, serving_other);
    put(&mut world.deployments, deployment("engine-legal", NODE, &["legal"]));
    for engine in ["engine-other-model", "engine-legal"] {
        put(&mut world.endpoint_slices, endpoint_slice(engine, NODE, true));
    }
    world.register(&[DEPLOYMENT, OTHER_DEPLOYMENT, "engine-other-model", "engine-legal"]);
    let key = key_hash("key-a");
    let requeued = || {
        let opened = world
            .control
            .open_request(&key, TraceId::random(), Some(&name(MODEL)), None, Class::default());
        let request = opened.unwrap().request;
        world.control.dispatch(&key, request, &name(DEPLOYMENT)).unwrap();
        world.control.requeue_request(&key, request).unwrap();
        request
    };

    // A refused dispatch ends its request, so each engine gets one of its own.
    let again = |engine: &str| world.control.dispatch(&key, requeued(), &name(engine));
    assert_eq!(denial(again("engine-legal")), Denial::DeploymentServesOtherLabel);
    assert!(matches!(
        denial(again("engine-other-model")),
        Denial::DeploymentServesOtherModel { .. }
    ));
    assert_eq!(again(OTHER_DEPLOYMENT).unwrap().deployment, OTHER_DEPLOYMENT);

    let closed = requeued();
    remove(
        &mut world.sessions,
        session("key-a", &user("alice", &["finance", "legal"]), &["finance"]),
    );
    assert_eq!(
        code(world.control.dispatch(&key, closed, &name(OTHER_DEPLOYMENT))),
        ErrorCode::InvalidApiKey
    );
    assert_eq!(
        denial(world.control.requeue_request(&key, closed)),
        Denial::UnknownRequest,
        "it ended"
    );
}
