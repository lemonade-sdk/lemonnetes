//! Keys for warm agent sandboxes: a pod from a warm pool starts with no key, and once an operator's
//! `SandboxClaim` names its `Sandbox`, the pod trades its projected `ServiceAccount` token for a
//! key of the claim's `User`, label, and class. The key's `Session` names the pod and the claim,
//! and lives only while the claim still names that pod's `Sandbox` as it did.

use std::collections::{BTreeMap, BTreeSet};

use k8s_openapi::api::authentication::v1::TokenReviewStatus;
use k8s_openapi::api::core::v1::Pod;
use kube::ResourceExt;
use kube::api::DynamicObject;

use crate::crd::{Class, Session};

/// The audience of the token a sandbox pod shows, which nothing else accepts.
pub const AUDIENCE: &str = "l8s-sandbox-key";
/// The claim's annotations an operator sets: the `User` the agent acts for, its label's tags
/// (comma-separated, empty for public), and its class.
pub const USER: &str = "l8s.lemonade-server.ai/user";
pub const LABEL: &str = "l8s.lemonade-server.ai/label";
pub const CLASS: &str = "l8s.lemonade-server.ai/class";
/// The `Session`'s annotations: the pod and the claim the key was issued to, by UID, and the
/// claim's annotations as they were then.
pub const POD: &str = "l8s.lemonade-server.ai/sandbox-pod";
pub const POD_UID: &str = "l8s.lemonade-server.ai/sandbox-pod-uid";
pub const CLAIM_UID: &str = "l8s.lemonade-server.ai/sandbox-claim-uid";
pub const CLAIM: &str = "l8s.lemonade-server.ai/sandbox-claim";
pub const SANDBOX: &str = "l8s.lemonade-server.ai/sandbox";
const POD_NAME: &str = "authentication.kubernetes.io/pod-name";
const POD_UID_EXTRA: &str = "authentication.kubernetes.io/pod-uid";

/// Why a sandbox pod gets no key.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// The token isn't an authenticated one for `AUDIENCE`, of the sandboxes' `ServiceAccount`,
    /// bound to a pod.
    Token(String),
    /// No claim names the pod's `Sandbox` yet.
    NotClaimed,
    /// The claim's annotations name no `User`, a class other than agent, or a label it may not have.
    Claim(String),
}

/// The pod a token is bound to, by name and UID.
#[derive(Debug, PartialEq, Eq)]
pub struct Bound {
    pub pod: String,
    pub uid: String,
}

/// What a claim asks for its pod's key.
#[derive(Debug, PartialEq, Eq)]
pub struct Claimed {
    pub user: String,
    pub label: Vec<String>,
    pub class: Class,
    /// The `Session`'s annotations, which the sweep checks the pod and the claim against.
    pub annotations: BTreeMap<String, String>,
}

/// The pod a `TokenReview`'s `status` names, if it's for `AUDIENCE` and of `account`, the sandbox
/// pods' `ServiceAccount` (`system:serviceaccount:NAMESPACE:NAME`).
pub fn admit(status: &TokenReviewStatus, account: &str) -> Result<Bound, Refused> {
    let refused = |why: &str| Err(Refused::Token(why.to_owned()));
    if status.authenticated != Some(true) {
        return refused("the token isn't authenticated");
    }
    if !status.audiences.iter().flatten().any(|a| a == AUDIENCE) {
        return refused("the token isn't for l8s-sandbox-key");
    }
    let Some(user) = &status.user else {
        return refused("the token names no account");
    };
    if user.username.as_deref() != Some(account) {
        return refused("the token isn't the agent sandboxes' ServiceAccount's");
    }
    let extra = |key: &str| {
        user.extra
            .as_ref()
            .and_then(|e| e.get(key))
            .and_then(|v| v.first())
            .filter(|v| !v.is_empty())
            .cloned()
    };
    match (extra(POD_NAME), extra(POD_UID_EXTRA)) {
        (Some(pod), Some(uid)) => Ok(Bound { pod, uid }),
        _ => refused("the token isn't bound to a pod"),
    }
}

/// The `Sandbox` that controls `pod`, if `pod` is the one `bound` names and isn't being deleted: its token
/// works through its grace period.
fn sandbox_of(pod: &Pod, bound: &Bound) -> Option<String> {
    (pod.uid().as_deref() == Some(bound.uid.as_str())
        && pod.name_any() == bound.pod
        && pod.metadata.deletion_timestamp.is_none())
    .then(|| {
        pod.owner_references()
            .iter()
            .find(|o| o.kind == "Sandbox" && o.controller == Some(true))
            .map(|o| o.name.clone())
    })
    .flatten()
}

/// The claim's `status.sandbox.name`, the `Sandbox` it holds.
fn holds(claim: &DynamicObject) -> Option<&str> {
    claim.data.pointer("/status/sandbox/name").and_then(|v| v.as_str())
}

/// What the one claim among `claims` that holds `pod`'s `Sandbox` asks for `bound`'s key, its
/// label within `clearance`, the claim's `User`'s, which `clearance_of` gives.
pub fn claimed(
    pod: &Pod,
    bound: &Bound,
    claims: &[DynamicObject],
    clearance_of: impl Fn(&str) -> Option<Vec<String>>,
) -> Result<Claimed, Refused> {
    let Some(sandbox) = sandbox_of(pod, bound) else {
        return Err(Refused::Token("the token's pod is no agent sandbox's".to_owned()));
    };
    // A claim being deleted keeps its sandbox while its finalizer runs, but no longer holds it for anyone.
    let mut holding = claims
        .iter()
        .filter(|c| c.metadata.deletion_timestamp.is_none() && holds(c) == Some(sandbox.as_str()));
    let (Some(claim), None) = (holding.next(), holding.next()) else {
        return Err(Refused::NotClaimed);
    };
    let annotations = claim.annotations();
    let refused = |why: String| Err(Refused::Claim(why));
    let Some(user) = annotations.get(USER).filter(|u| !u.is_empty()) else {
        return refused(format!("claim {} names no {USER}", claim.name_any()));
    };
    let label: Vec<String> = annotations
        .get(LABEL)
        .map_or("", String::as_str)
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect();
    let class = match annotations.get(CLASS).map(String::as_str) {
        None | Some("agent") => Class::Agent,
        Some(other) => return refused(format!("an agent's key is of class agent, not {other}")),
    };
    let Some(clearance) = clearance_of(user) else {
        return refused(format!("no User {user}"));
    };
    if let Some(tag) = label.iter().find(|t| !clearance.contains(t)) {
        return refused(format!("{user} isn't cleared for {tag}"));
    }
    let mut kept = BTreeMap::from([
        (POD.to_owned(), bound.pod.clone()),
        (POD_UID.to_owned(), bound.uid.clone()),
        (CLAIM.to_owned(), claim.name_any()),
        (CLAIM_UID.to_owned(), claim.uid().unwrap_or_default()),
        (SANDBOX.to_owned(), sandbox.clone()),
    ]);
    for key in [USER, LABEL, CLASS] {
        if let Some(value) = annotations.get(key) {
            kept.insert(key.to_owned(), value.clone());
        }
    }
    Ok(Claimed {
        user: user.clone(),
        label,
        class,
        annotations: kept,
    })
}

/// Whether `session`, if it was issued to a sandbox pod, may still work: its pod is `pod`, by
/// UID, and its claim is `claim`, by UID, neither being deleted, still holding the same `Sandbox`
/// with the same annotations. A session issued otherwise always may.
pub fn still_held(session: &Session, pod: Option<&Pod>, claim: Option<&DynamicObject>) -> bool {
    let kept = session.annotations();
    let Some(pod_uid) = kept.get(POD_UID) else {
        return true;
    };
    let (Some(pod), Some(claim)) = (pod, claim) else {
        return false;
    };
    if pod.metadata.deletion_timestamp.is_some() || claim.metadata.deletion_timestamp.is_some() {
        return false;
    }
    pod.uid().as_ref() == Some(pod_uid)
        && claim.uid() == kept.get(CLAIM_UID).cloned()
        && holds(claim) == kept.get(SANDBOX).map(String::as_str)
        && [USER, LABEL, CLASS]
            .iter()
            .all(|key| claim.annotations().get(*key) == kept.get(*key))
}

#[cfg(test)]
mod tests;

/// The pods and claims that `sessions` issued to sandbox pods name, each once.
pub fn named(sessions: &[Session]) -> (BTreeSet<String>, BTreeSet<String>) {
    let held = sessions
        .iter()
        .map(ResourceExt::annotations)
        .filter(|kept| kept.contains_key(POD_UID));
    let (mut pods, mut claims) = (BTreeSet::new(), BTreeSet::new());
    for kept in held {
        pods.extend(kept.get(POD).cloned());
        claims.extend(kept.get(CLAIM).cloned());
    }
    (pods, claims)
}
