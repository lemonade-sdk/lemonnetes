//! `l8s user` and `l8s key`: people, each person's clearance, and keys.

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use control::KeyHash;
use control::crd::{Session, SessionSpec, User, UserSpec};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use k8s_openapi::jiff::{SignedDuration, Span, SpanRelativeTo, Timestamp};
use kube::api::{DeleteParams, ListParams, ObjectMeta, Patch, PatchParams, PostParams};
use kube::{Api, Client, Resource};

use crate::config::OPERATORS;
use crate::plan::FIELD_MANAGER;

/// Taken off each requested lifetime, so a key the API server's clock sees as slightly longer
/// still fits the install's maximum.
const CLOCK_SKEW_MARGIN: SignedDuration = SignedDuration::from_mins(5);
/// The gateway's setting for the longest a key works, which the chart sets from
/// `sessions.maxLifetimeDays`.
const MAX_DAYS: &str = "L8S_MAX_SESSION_DAYS";

/// A positive lifetime such as `90m`, `8h`, or `30d`, a day being 24 hours.
pub fn lifetime(text: &str) -> Result<SignedDuration, String> {
    let duration = text
        .parse::<Span>()
        .and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours()))
        .map_err(|e| format!("{text}: {e}"))?;
    if duration <= CLOCK_SKEW_MARGIN {
        return Err(format!(
            "{text}: a key must last longer than the {CLOCK_SKEW_MARGIN:#} kept for clock skew"
        ));
    }
    Ok(duration)
}

fn is_key_id(given: &str) -> bool {
    given.len() == 64
        && given
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn new_key() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "the system's random source failed".to_owned())?;
    Ok(format!("l8s-{}", hex::encode(bytes)))
}

/// The API server's refusal, as l8s says it: what went wrong, and how to fix it.
fn refusal(error: &kube::Error, doing: &str) -> String {
    let kube::Error::Api(status) = error else {
        return format!("{doing}: {error}");
    };
    if let Some((_, denied)) = status.message.split_once("denied request: ") {
        return format!(
            "{denied}: issue keys as a member, with --as <you> --as-group {OPERATORS}, which needs the right to impersonate that group"
        );
    }
    if status.is_forbidden() && status.message.contains("cannot impersonate") {
        return format!(
            "{doing}: you may not act in {OPERATORS}; ask a cluster admin for the right to impersonate it, or issue keys under a kubeconfig in that group"
        );
    }
    format!("{doing}: {}", status.message)
}

/// The longest a key in `namespace` may last, in days, as its gateway's Deployment sets it.
async fn max_days(client: Client, namespace: &str) -> Result<i64, String> {
    let gateways: Api<Deployment> = Api::namespaced(client, namespace);
    let listed = gateways
        .list(
            &ListParams::default()
                .labels("app.kubernetes.io/name=l8s,app.kubernetes.io/component=gateway"),
        )
        .await
        .map_err(|e| refusal(&e, &format!("finding the gateway in {namespace}")))?;
    let gateway = match listed.items.as_slice() {
        [gateway] => gateway,
        [] => {
            return Err(format!(
                "no Lemonnetes gateway runs in {namespace}: install the chart with gateway.enabled=true, or pass -n with the gateway's namespace"
            ));
        }
        more => {
            return Err(format!(
                "{namespace} has {} Lemonnetes gateways, not one",
                more.len()
            ));
        }
    };
    // k8s-openapi's Deployment always has a spec; its pod template's spec is optional.
    let pod = gateway
        .spec
        .template
        .spec
        .as_ref()
        .ok_or_else(|| format!("the gateway in {namespace} has no pod spec"))?;
    pod.containers
        .iter()
        .flat_map(|c| c.env.iter().flatten())
        .find(|e| e.name == MAX_DAYS)
        .and_then(|e| e.value.as_deref()?.parse().ok())
        .ok_or_else(|| format!("the gateway in {namespace} doesn't set {MAX_DAYS}"))
}

/// Issues a key to `user` and returns it; Lemonnetes keeps only its SHA-256.
pub async fn create_key(
    client: Client,
    namespace: &str,
    user: &str,
    label: Vec<String>,
    expires: SignedDuration,
    dry_run: bool,
) -> Result<String, String> {
    let max_days = max_days(client.clone(), namespace).await?;
    if expires > SignedDuration::from_hours(max_days.saturating_mul(24)) {
        return Err(format!(
            "keys in {namespace} last at most {max_days} days (sessions.maxLifetimeDays)"
        ));
    }
    let users: Api<User> = Api::namespaced(client.clone(), namespace);
    let owner = match users.get(user).await {
        Ok(owner) => owner,
        Err(kube::Error::Api(status)) if status.is_not_found() => {
            return Err(format!(
                "no User {user} in {namespace}: l8s user add {user} makes one"
            ));
        }
        Err(e) => return Err(refusal(&e, &format!("reading User {user}"))),
    };
    if let Some(tag) = label.iter().find(|t| !owner.spec.clearance.contains(t)) {
        return Err(format!("{user} isn't cleared for {tag}"));
    }
    let key = new_key()?;
    let expires_at = Timestamp::now()
        .checked_add(expires - CLOCK_SKEW_MARGIN)
        .map_err(|e| e.to_string())?;
    let session = Session {
        metadata: ObjectMeta {
            name: Some(String::from(KeyHash::of(&key))),
            owner_references: owner.owner_ref(&()).map(|o| vec![o]),
            ..ObjectMeta::default()
        },
        spec: SessionSpec {
            label,
            expires_at: Time(expires_at),
        },
    };
    let params = PostParams {
        dry_run,
        ..PostParams::default()
    };
    Api::<Session>::namespaced(client, namespace)
        .create(&params, &session)
        .await
        .map_err(|e| refusal(&e, "issuing the key"))?;
    if dry_run {
        eprintln!(
            "Would issue a key to {user}, expiring at {expires_at}; the dry run issued none."
        );
    } else {
        eprintln!("Issued a key to {user}, expiring at {expires_at}. It's shown only once:");
    }
    Ok(key)
}

/// Closes the key with `id`, or the key itself on standard input.
pub async fn close_key(
    client: Client,
    namespace: &str,
    id: Option<String>,
    dry_run: bool,
) -> Result<(), String> {
    let name = match id {
        Some(id) if is_key_id(&id) => id,
        Some(_) => {
            return Err(
                "give the key's ID from l8s key list, or pass the key on standard input".to_owned(),
            );
        }
        None => {
            let key = std::io::read_to_string(std::io::stdin()).map_err(|e| e.to_string())?;
            String::from(KeyHash::of(key.trim()))
        }
    };
    let params = DeleteParams {
        dry_run,
        ..DeleteParams::default()
    };
    Api::<Session>::namespaced(client, namespace)
        .delete(&name, &params)
        .await
        .map_err(|e| refusal(&e, &format!("closing key {name}")))?;
    eprintln!("Closed key {name}.");
    Ok(())
}

pub async fn list_keys(client: Client, namespace: &str) -> Result<String, String> {
    let sessions = Api::<Session>::namespaced(client, namespace)
        .list(&ListParams::default())
        .await
        .map_err(|e| refusal(&e, "listing keys"))?;
    let mut rows = vec![["ID", "USER", "LABEL", "EXPIRES"].map(str::to_owned)];
    for session in sessions {
        let owner = session
            .metadata
            .owner_references
            .iter()
            .flatten()
            .find(|o| o.kind == "User")
            .map_or("", |o| o.name.as_str());
        rows.push([
            session.metadata.name.clone().unwrap_or_default(),
            owner.to_owned(),
            tags(&session.spec.label),
            session.spec.expires_at.0.to_string(),
        ]);
    }
    Ok(table(&rows))
}

fn tags(tags: &[String]) -> String {
    if tags.is_empty() {
        "public".to_owned()
    } else {
        tags.join(",")
    }
}

/// Rows in columns two spaces apart.
pub fn table<const N: usize>(rows: &[[String; N]]) -> String {
    let widths: Vec<usize> = (0..N)
        .map(|i| {
            rows.iter()
                .filter_map(|r| r.get(i))
                .map(|c| c.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    rows.iter()
        .map(|row| {
            let line: Vec<String> = row
                .iter()
                .zip(&widths)
                .map(|(cell, width)| format!("{cell:<width$}"))
                .collect();
            line.join("  ").trim_end().to_owned() + "\n"
        })
        .collect()
}

/// Creates or updates `name`'s User with `clearance`.
pub async fn add_user(
    client: Client,
    namespace: &str,
    name: &str,
    clearance: Vec<String>,
    dry_run: bool,
) -> Result<(), String> {
    let user = User {
        metadata: ObjectMeta {
            name: Some(name.to_owned()),
            ..ObjectMeta::default()
        },
        spec: UserSpec { clearance },
    };
    let mut params = PatchParams::apply(FIELD_MANAGER);
    params.dry_run = dry_run;
    Api::<User>::namespaced(client, namespace)
        .patch(name, &params, &Patch::Apply(&user))
        .await
        .map_err(|e| refusal(&e, &format!("applying User {name}")))?;
    eprintln!("User {name} is cleared for {}.", tags(&user.spec.clearance));
    Ok(())
}

pub async fn list_users(client: Client, namespace: &str) -> Result<String, String> {
    let users = Api::<User>::namespaced(client, namespace)
        .list(&ListParams::default())
        .await
        .map_err(|e| refusal(&e, "listing Users"))?;
    let mut rows = vec![["NAME", "CLEARANCE"].map(str::to_owned)];
    for user in users {
        rows.push([
            user.metadata.name.clone().unwrap_or_default(),
            tags(&user.spec.clearance),
        ]);
    }
    Ok(table(&rows))
}

/// Deletes `name`'s User, which closes all of the User's keys.
pub async fn remove_user(
    client: Client,
    namespace: &str,
    name: &str,
    dry_run: bool,
) -> Result<(), String> {
    let params = DeleteParams {
        dry_run,
        ..DeleteParams::default()
    };
    Api::<User>::namespaced(client, namespace)
        .delete(name, &params)
        .await
        .map_err(|e| refusal(&e, &format!("removing User {name}")))?;
    eprintln!("Removed User {name}, and closed all of {name}'s keys.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifetimes_are_positive_spans_longer_than_the_clock_skew_margin() {
        assert_eq!(lifetime("90m").unwrap(), SignedDuration::from_mins(90));
        assert_eq!(lifetime("8h").unwrap(), SignedDuration::from_hours(8));
        assert_eq!(lifetime("30d").unwrap(), SignedDuration::from_hours(720));
        assert_eq!(lifetime("1d 12h").unwrap(), SignedDuration::from_hours(36));
        for bad in ["", "d", "0d", "-1d", "30", "5m", "1 month"] {
            assert!(lifetime(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_key_is_long_and_random_and_its_id_is_a_sha256() {
        let key = new_key().unwrap();
        assert!(key.starts_with("l8s-") && key.len() == 68);
        assert_ne!(new_key().unwrap(), key);
        assert!(is_key_id(&String::from(KeyHash::of(&key))));
        assert!(!is_key_id(&key));
    }

    /// The API server's answer, as kind's sends it.
    fn api_error(json: &str) -> kube::Error {
        kube::Error::Api(Box::new(serde_json::from_str(json).unwrap()))
    }

    #[test]
    fn the_admission_policy_s_refusal_says_how_to_act_as_an_operator() {
        let denied = api_error(
            r#"{"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure","message":"sessions.l8s.lemonade-server.ai \"0000000000000000000000000000000000000000000000000000000000000000\" is forbidden: ValidatingAdmissionPolicy 'l8s-lemonade-lemonade-sessions' with binding 'l8s-lemonade-lemonade-sessions' denied request: only l8s:operators create sessions","reason":"Forbidden","details":{"name":"0000000000000000000000000000000000000000000000000000000000000000","group":"l8s.lemonade-server.ai","kind":"sessions","causes":[{"message":"ValidatingAdmissionPolicy 'l8s-lemonade-lemonade-sessions' with binding 'l8s-lemonade-lemonade-sessions' denied request: only l8s:operators create sessions"}]},"code":403}"#,
        );
        assert_eq!(
            refusal(&denied, "issuing the key"),
            "only l8s:operators create sessions: issue keys as a member, with --as <you> --as-group l8s:operators, which needs the right to impersonate that group"
        );
    }

    #[test]
    fn a_refused_impersonation_says_who_grants_it() {
        let refused = api_error(
            r#"{"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure","message":"users \"alice\" is forbidden: User \"system:serviceaccount:default:l8s-cli-sa\" cannot impersonate resource \"users\" in API group \"\" at the cluster scope","reason":"Forbidden","details":{"name":"alice","kind":"users"},"code":403}"#,
        );
        assert_eq!(
            refusal(&refused, "reading User alice"),
            "reading User alice: you may not act in l8s:operators; ask a cluster admin for the right to impersonate it, or issue keys under a kubeconfig in that group"
        );
    }

    #[test]
    fn other_refusals_keep_the_api_server_s_message_alone() {
        let forbidden = api_error(
            r#"{"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure","message":"users.l8s.lemonade-server.ai is forbidden: User \"system:serviceaccount:default:l8s-cli-sa\" cannot list resource \"users\" in API group \"l8s.lemonade-server.ai\" in the namespace \"lemonade\"","reason":"Forbidden","details":{"group":"l8s.lemonade-server.ai","kind":"users"},"code":403}"#,
        );
        assert_eq!(
            refusal(&forbidden, "listing Users"),
            "listing Users: users.l8s.lemonade-server.ai is forbidden: User \"system:serviceaccount:default:l8s-cli-sa\" cannot list resource \"users\" in API group \"l8s.lemonade-server.ai\" in the namespace \"lemonade\""
        );
    }

    #[test]
    fn columns_line_up() {
        let rows = [
            ["NAME", "CLEARANCE"].map(str::to_owned),
            ["alice", "finance,legal"].map(str::to_owned),
        ];
        assert_eq!(table(&rows), "NAME   CLEARANCE\nalice  finance,legal\n");
    }
}
