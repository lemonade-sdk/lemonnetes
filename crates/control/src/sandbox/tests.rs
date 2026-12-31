use k8s_openapi::api::authentication::v1::UserInfo;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, OwnerReference};
use kube::api::ApiResource;
use kube::core::GroupVersionKind;
use serde_json::json;

use super::*;
use crate::crd::SessionSpec;

const ACCOUNT: &str = "system:serviceaccount:agents:lemonade-gas-sandbox";

fn review(user: Option<(&str, &[(&str, &str)])>, audience: &str) -> TokenReviewStatus {
    TokenReviewStatus {
        authenticated: Some(true),
        audiences: Some(vec![audience.to_owned()]),
        user: user.map(|(name, extra)| UserInfo {
            username: Some(name.to_owned()),
            extra: Some(
                extra
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), vec![(*v).to_owned()]))
                    .collect(),
            ),
            ..UserInfo::default()
        }),
        ..TokenReviewStatus::default()
    }
}

fn bound_review() -> TokenReviewStatus {
    review(
        Some((ACCOUNT, &[(POD_NAME, "warm-1"), (POD_UID_EXTRA, "pod-1")])),
        AUDIENCE,
    )
}

fn pod(uid: &str, sandbox: &str) -> Pod {
    Pod {
        metadata: ObjectMeta {
            name: Some("warm-1".to_owned()),
            uid: Some(uid.to_owned()),
            owner_references: Some(vec![OwnerReference {
                api_version: "agents.x-k8s.io/v1beta1".to_owned(),
                kind: "Sandbox".to_owned(),
                name: sandbox.to_owned(),
                uid: "sandbox-1".to_owned(),
                controller: Some(true),
                ..OwnerReference::default()
            }]),
            ..ObjectMeta::default()
        },
        ..Pod::default()
    }
}

fn claim(name: &str, sandbox: &str, annotations: &[(&str, &str)]) -> DynamicObject {
    let resource = ApiResource::from_gvk(&GroupVersionKind::gvk(
        "extensions.agents.x-k8s.io",
        "v1beta1",
        "SandboxClaim",
    ));
    let mut claim = DynamicObject::new(name, &resource).data(json!({"status": {"sandbox": {"name": sandbox}}}));
    claim.metadata.uid = Some(format!("{name}-uid"));
    claim.metadata.annotations = Some(
        annotations
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    );
    claim
}

fn alice(user: &str) -> Option<Vec<String>> {
    (user == "alice").then(|| vec!["finance".to_owned()])
}

fn bound() -> Bound {
    Bound {
        pod: "warm-1".to_owned(),
        uid: "pod-1".to_owned(),
    }
}

#[test]
fn a_pod_bound_token_of_the_sandboxes_account_for_its_audience_names_its_pod() {
    assert_eq!(admit(&bound_review(), ACCOUNT), Ok(bound()));
}

#[test]
fn any_other_token_is_refused() {
    let pod = [(POD_NAME, "warm-1"), (POD_UID_EXTRA, "pod-1")];
    let unauthenticated = TokenReviewStatus {
        authenticated: Some(false),
        ..bound_review()
    };
    for (status, why) in [
        (unauthenticated, "the token isn't authenticated"),
        (
            review(Some((ACCOUNT, &pod)), "gas-signer"),
            "the token isn't for l8s-sandbox-key",
        ),
        (review(None, AUDIENCE), "the token names no account"),
        (
            review(Some(("system:serviceaccount:agents:other", &pod)), AUDIENCE),
            "the token isn't the agent sandboxes' ServiceAccount's",
        ),
        (review(Some((ACCOUNT, &[])), AUDIENCE), "the token isn't bound to a pod"),
    ] {
        assert_eq!(admit(&status, ACCOUNT), Err(Refused::Token(why.to_owned())));
    }
}

#[test]
fn a_claim_holding_the_pod_s_sandbox_gives_its_user_label_and_class() {
    let claims = [
        claim("other", "sandbox-2", &[(USER, "bob")]),
        claim("alice-1", "sandbox-1", &[(USER, "alice"), (LABEL, "finance")]),
    ];
    let claimed = claimed(&pod("pod-1", "sandbox-1"), &bound(), &claims, alice).unwrap();
    assert_eq!(
        (claimed.user.as_str(), claimed.label.as_slice(), claimed.class),
        ("alice", ["finance".to_owned()].as_slice(), Class::Agent)
    );
    assert_eq!(claimed.annotations[CLAIM_UID], "alice-1-uid");
    assert_eq!(claimed.annotations[SANDBOX], "sandbox-1");
}

#[test]
fn an_unclaimed_pod_or_another_pod_gets_nothing() {
    let claims = [claim("other", "sandbox-2", &[(USER, "alice")])];
    assert_eq!(
        claimed(&pod("pod-1", "sandbox-1"), &bound(), &claims, alice),
        Err(Refused::NotClaimed)
    );
    let refused = claimed(&pod("pod-2", "sandbox-1"), &bound(), &claims, alice);
    assert!(matches!(refused, Err(Refused::Token(_))), "{refused:?}");
}

#[test]
fn a_claim_label_or_class_past_the_user_s_clearance_is_refused() {
    let pod = pod("pod-1", "sandbox-1");
    for (annotations, why) in [
        (
            vec![(USER, "alice"), (LABEL, "finance,legal")],
            "alice isn't cleared for legal",
        ),
        (
            vec![(USER, "alice"), (CLASS, "interactive")],
            "an agent's key is of class agent, not interactive",
        ),
        (
            vec![(USER, "alice"), (CLASS, "background")],
            "an agent's key is of class agent, not background",
        ),
        (vec![(USER, "mallory")], "no User mallory"),
        (
            vec![(LABEL, "finance")],
            "claim alice-1 names no l8s.lemonade-server.ai/user",
        ),
    ] {
        let claims = [claim("alice-1", "sandbox-1", &annotations)];
        assert_eq!(
            claimed(&pod, &bound(), &claims, alice),
            Err(Refused::Claim(why.to_owned()))
        );
    }
}

#[test]
fn a_session_lasts_only_while_its_claim_holds_its_pod_as_it_did() {
    let pod = pod("pod-1", "sandbox-1");
    let held = claim("alice-1", "sandbox-1", &[(USER, "alice"), (LABEL, "finance")]);
    let issued = claimed(&pod, &bound(), std::slice::from_ref(&held), alice).unwrap();
    let session = Session {
        metadata: ObjectMeta {
            annotations: Some(issued.annotations),
            ..ObjectMeta::default()
        },
        spec: SessionSpec {
            label: issued.label,
            expiration_time: k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(k8s_openapi::jiff::Timestamp::now()),
            class: issued.class,
        },
    };
    assert!(still_held(&session, Some(&pod), Some(&held)));
    let relabelled = claim("alice-1", "sandbox-1", &[(USER, "alice"), (LABEL, "")]);
    let moved = claim("alice-1", "sandbox-2", &[(USER, "alice"), (LABEL, "finance")]);
    let replaced = claim("alice-2", "sandbox-1", &[(USER, "alice"), (LABEL, "finance")]);
    for (pod, claim) in [
        (Some(&pod), Some(&relabelled)),
        (Some(&pod), Some(&moved)),
        (Some(&pod), Some(&replaced)),
        (None, Some(&held)),
        (Some(&pod), None),
    ] {
        assert!(!still_held(&session, pod, claim));
    }
    let mut person = session.clone();
    person.metadata.annotations = None;
    assert!(still_held(&person, None, None));
}

#[test]
fn a_claim_or_pod_being_deleted_holds_nothing() {
    let deleting = k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(k8s_openapi::jiff::Timestamp::now());
    let pod = pod("pod-1", "sandbox-1");
    let held = claim("alice-1", "sandbox-1", &[(USER, "alice"), (LABEL, "finance")]);
    let mut ending = held.clone();
    ending.metadata.deletion_timestamp = Some(deleting.clone());
    assert_eq!(
        claimed(&pod, &bound(), std::slice::from_ref(&ending), alice),
        Err(Refused::NotClaimed)
    );
    let issued = claimed(&pod, &bound(), std::slice::from_ref(&held), alice).unwrap();
    let session = Session {
        metadata: ObjectMeta {
            annotations: Some(issued.annotations),
            ..ObjectMeta::default()
        },
        spec: SessionSpec {
            label: issued.label,
            expiration_time: deleting.clone(),
            class: issued.class,
        },
    };
    assert!(still_held(&session, Some(&pod), Some(&held)));
    assert!(!still_held(&session, Some(&pod), Some(&ending)));
    let mut stopping = pod.clone();
    stopping.metadata.deletion_timestamp = Some(deleting);
    assert!(!still_held(&session, Some(&stopping), Some(&held)));
}

#[test]
fn a_pod_being_deleted_gets_no_key() {
    let mut stopping = pod("pod-1", "sandbox-1");
    stopping.metadata.deletion_timestamp = Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
        k8s_openapi::jiff::Timestamp::now(),
    ));
    let claims = [claim("alice-1", "sandbox-1", &[(USER, "alice")])];
    assert!(matches!(
        claimed(&stopping, &bound(), &claims, alice),
        Err(Refused::Token(_))
    ));
}

#[test]
fn a_scan_reads_each_pod_and_claim_once_however_many_sessions_name_them() {
    let session = |pod: &str, claim: &str| Session {
        metadata: ObjectMeta {
            annotations: Some(BTreeMap::from([
                (POD.to_owned(), pod.to_owned()),
                (POD_UID.to_owned(), "u".to_owned()),
                (CLAIM.to_owned(), claim.to_owned()),
            ])),
            ..ObjectMeta::default()
        },
        spec: SessionSpec {
            label: Vec::new(),
            expiration_time: k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(k8s_openapi::jiff::Timestamp::now()),
            class: Class::Agent,
        },
    };
    let sessions = [session("p1", "c1"), session("p1", "c1"), session("p2", "c2")];
    let (pods, claims) = named(&sessions);
    assert_eq!(pods.into_iter().collect::<Vec<_>>(), ["p1", "p2"]);
    assert_eq!(claims.into_iter().collect::<Vec<_>>(), ["c1", "c2"]);
}
