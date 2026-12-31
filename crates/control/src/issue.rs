//! Issuing keys: a key is a `Session` named by the key's SHA-256, owned by its `User`, so
//! Lemonnetes never keeps the key itself.

use std::collections::BTreeMap;

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use k8s_openapi::jiff::{SignedDuration, Timestamp};
use kube::api::{ObjectMeta, PostParams};
use kube::{Api, Resource};

use crate::KeyHash;
use crate::crd::{Class, Session, SessionSpec, User};

/// A key just issued, and when it stops working.
pub struct Issued {
    pub key: String,
    pub expires_at: Timestamp,
}

/// Why a key wasn't issued.
#[derive(Debug)]
pub enum Refused {
    /// No `User` of that name.
    NoUser,
    /// The API server didn't answer the read of the `User`.
    ReadingUser(kube::Error),
    /// The `User` isn't cleared for this tag of the label.
    NotCleared(String),
    /// The system's random source failed.
    Random,
    /// The expiry doesn't fit a timestamp.
    Clock(String),
    /// The API server refused the `Session`.
    Creating(kube::Error),
}

/// A new key: 32 random bytes, in hex, after `l8s-`.
pub fn new_key() -> Result<String, Refused> {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).map_err(|_| Refused::Random)?;
    Ok(format!("l8s-{}", hex::encode(bytes)))
}

/// Issues a key to the `User` `user` at `label`, its requests served as `class`, working for
/// `lasts` from now, in whole seconds, with `annotations` on its `Session`; with `dry_run`, the
/// API server checks the `Session` but keeps nothing.
#[expect(
    clippy::too_many_arguments,
    reason = "the APIs it reads and writes, and each of the Session's fields"
)]
pub async fn issue(
    users: &Api<User>,
    sessions: &Api<Session>,
    user: &str,
    label: Vec<String>,
    class: Class,
    lasts: SignedDuration,
    annotations: BTreeMap<String, String>,
    dry_run: bool,
) -> Result<Issued, Refused> {
    let owner = match users.get(user).await {
        Ok(owner) => owner,
        Err(kube::Error::Api(status)) if status.is_not_found() => return Err(Refused::NoUser),
        Err(e) => return Err(Refused::ReadingUser(e)),
    };
    if let Some(tag) = label.iter().find(|t| !owner.spec.clearance.contains(t)) {
        return Err(Refused::NotCleared(tag.clone()));
    }
    let key = new_key()?;
    // In whole seconds, as the Session keeps it.
    let expires_at = Timestamp::now()
        .checked_add(lasts)
        .and_then(|t| Timestamp::from_second(t.as_second()))
        .map_err(|e| Refused::Clock(e.to_string()))?;
    let session = Session {
        metadata: ObjectMeta {
            name: Some(String::from(KeyHash::of(&key))),
            owner_references: owner.owner_ref(&()).map(|o| vec![o]),
            annotations: (!annotations.is_empty()).then_some(annotations),
            ..ObjectMeta::default()
        },
        spec: SessionSpec {
            label,
            expiration_time: Time(expires_at),
            class,
        },
    };
    let params = PostParams {
        dry_run,
        ..PostParams::default()
    };
    sessions.create(&params, &session).await.map_err(Refused::Creating)?;
    Ok(Issued { key, expires_at })
}
