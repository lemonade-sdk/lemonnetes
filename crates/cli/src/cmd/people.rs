//! `l8s user` and `l8s key`: people, each person's clearance, and keys.

use std::fmt;
use std::fs;
use std::io::IsTerminal;
use std::path::Path;
use std::str::FromStr;

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use control::KeyHash;
use control::crd::{Class, Session, SessionSpec, User, UserSpec};
use k8s_openapi::ByteString;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::Secret;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use k8s_openapi::jiff::{SignedDuration, Span, SpanRelativeTo, Timestamp};
use kube::api::{DeleteParams, ListParams, ObjectMeta, Patch, PatchParams, PostParams};
use kube::{Api, Client, Resource, ResourceExt};

use crate::config::OPERATORS;
use crate::plan::{FIELD_MANAGER, write_private};
use serde_json::Value;

/// Taken off each requested lifetime, so a key the API server's clock sees as slightly longer
/// still fits the install's maximum.
const CLOCK_SKEW_MARGIN: SignedDuration = SignedDuration::from_mins(5);
/// The field of a key Secret that holds the key, and its annotations: the install that issued
/// the key, and when it expires.
pub const SECRET_KEY: &str = "key";
pub const ISSUER: &str = "l8s.lemonade-server.ai/namespace";
const EXPIRES: &str = "l8s.lemonade-server.ai/expires-at";
/// The gateway's setting for the longest a key works, which the chart sets from
/// `sessions.maxLifetimeDays`.
const MAX_DAYS: &str = "L8S_MAX_SESSION_DAYS";

/// A tag of a clearance or a label, which is never public, the empty label's name.
pub fn tag(text: &str) -> Result<String, String> {
    if text == "public" {
        return Err("public is the empty label: leave the flag out".to_owned());
    }
    Ok(text.to_owned())
}

/// A positive lifetime such as `90m`, `8h`, or `30d`, a day being 24 hours.
pub fn lifetime(text: &str) -> Result<SignedDuration, String> {
    let duration = text
        .parse::<Span>()
        .map_err(|e| {
            if text.trim().bytes().all(|b| b.is_ascii_digit()) {
                format!("{text}: give a number and a unit, such as 8h or 30d")
            } else {
                format!("{text}: {e}")
            }
        })?
        .to_duration(SpanRelativeTo::days_are_24_hours())
        .map_err(|e| format!("{text}: {e}"))?;
    if duration <= CLOCK_SKEW_MARGIN {
        return Err(format!(
            "{text}: a key must last longer than the {CLOCK_SKEW_MARGIN:#} kept for clock skew"
        ));
    }
    Ok(duration)
}

fn is_key_id(given: &str) -> bool {
    given.len() == 64 && given.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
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

/// Why l8s couldn't read the gateway's Deployment in `namespace`: the chart grants
/// l8s:operators that only with the gateway on, so a refusal other than the impersonation's
/// most likely means it's off.
fn gateway_refusal(error: &kube::Error, namespace: &str) -> String {
    let doing = format!("finding the gateway in {namespace}");
    match error {
        kube::Error::Api(status) if status.is_forbidden() && !status.message.contains("cannot impersonate") => {
            format!(
                "{doing}: {OPERATORS} may not read it, as when the gateway is off. Keys need the gateway: turn it on with l8s install --values and a file holding gateway: {{enabled: true}}, or helm upgrade --reset-then-reuse-values --set gateway.enabled=true. The API server said: {}",
                status.message
            )
        }
        _ => refusal(error, &doing),
    }
}

/// The longest a key in `namespace` may last, in days, as its gateway's Deployment sets it.
async fn max_days(client: Client, namespace: &str) -> Result<i64, String> {
    let gateways: Api<Deployment> = Api::namespaced(client, namespace);
    let listed = gateways
        .list(&ListParams::default().labels("app.kubernetes.io/name=l8s,app.kubernetes.io/component=gateway"))
        .await
        .map_err(|e| gateway_refusal(&e, namespace))?;
    let gateway = match listed.items.as_slice() {
        [gateway] => gateway,
        [] => {
            return Err(format!(
                "no Lemonnetes gateway runs in {namespace}: install the chart with gateway.enabled=true, or pass -n with the gateway's namespace"
            ));
        }
        more => {
            return Err(format!("{namespace} has {} Lemonnetes gateways, not one", more.len()));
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

/// A key just issued, and when it stops working.
pub struct Issued {
    pub key: String,
    pub expires_at: Timestamp,
}

/// Issues a key to `user` at `label`, its requests served as `class`; Lemonnetes keeps only its
/// SHA-256.
pub async fn create_key(
    client: Client,
    namespace: &str,
    user: &str,
    label: Vec<String>,
    class: Class,
    expires: SignedDuration,
    dry_run: bool,
) -> Result<Issued, String> {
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
            return Err(format!("no User {user} in {namespace}: l8s user add {user} makes one"));
        }
        Err(e) => return Err(refusal(&e, &format!("reading User {user}"))),
    };
    if let Some(tag) = label.iter().find(|t| !owner.spec.clearance.contains(t)) {
        return Err(format!("{user} isn't cleared for {tag}"));
    }
    let key = new_key()?;
    // In whole seconds, as the Session keeps it.
    let expires_at = Timestamp::now()
        .checked_add(expires - CLOCK_SKEW_MARGIN)
        .and_then(|t| Timestamp::from_second(t.as_second()))
        .map_err(|e| e.to_string())?;
    let session = Session {
        metadata: ObjectMeta {
            name: Some(String::from(KeyHash::of(&key))),
            owner_references: owner.owner_ref(&()).map(|o| vec![o]),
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
    Api::<Session>::namespaced(client, namespace)
        .create(&params, &session)
        .await
        .map_err(|e| refusal(&e, "issuing the key"))?;
    Ok(Issued { key, expires_at })
}

/// Saves `key` as `user`'s in `saved`, readable only by you, and gives the ID of the saved key it
/// replaced, which still works.
pub fn save_key(saved: &Path, user: &str, key: &str) -> Result<Option<String>, String> {
    let _held = held(saved)?;
    let path = saved.join(user);
    let replaced = fs::read_to_string(&path)
        .ok()
        .map(|old| String::from(KeyHash::of(old.trim())));
    write_private(&path, format!("{key}\n").as_bytes())?;
    Ok(replaced)
}

/// The lock beside `saved`, held until dropped, so one l8s's read and replace or delete of a saved key
/// never interleaves with another's.
fn held(saved: &Path) -> Result<fs::File, String> {
    let mut made = fs::DirBuilder::new();
    made.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut made, 0o700);
    made.create(saved).map_err(|e| format!("{}: {e}", saved.display()))?;
    let mut name = saved.file_name().unwrap_or_default().to_owned();
    name.push(".lock");
    let path = saved.with_file_name(name);
    let lock = fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    lock.lock().map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(lock)
}

/// Deletes the keys saved in `saved` that `closed`, given the person and the key, says no longer
/// work.
pub fn delete_saved(saved: &Path, closed: impl Fn(&str, &str) -> bool) -> Result<(), String> {
    if !saved.exists() {
        return Ok(());
    }
    let _held = held(saved)?;
    for entry in fs::read_dir(saved).into_iter().flatten().flatten() {
        // A key a save is still writing.
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(key) = fs::read_to_string(&path) else {
            continue;
        };
        if closed(&entry.file_name().to_string_lossy(), key.trim()) {
            fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            eprintln!("Deleted the saved key {}.", path.display());
        }
    }
    Ok(())
}

/// The Secret an app reads its key from, as `<namespace>/<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeySecret {
    pub namespace: String,
    pub name: String,
}

impl FromStr for KeySecret {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        match text.split_once('/') {
            Some((namespace, name)) if !namespace.is_empty() && !name.is_empty() && !name.contains('/') => Ok(Self {
                namespace: namespace.to_owned(),
                name: name.to_owned(),
            }),
            _ => Err(format!("{text}: give the Secret as <namespace>/<name>")),
        }
    }
}

impl fmt::Display for KeySecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.namespace, self.name)
    }
}

/// What a key Secret holds: the Secret, if it exists, and its key's Session, if the key works.
pub struct Held {
    pub secret: Option<Secret>,
    pub live: Option<Session>,
}

/// The User a Session's key belongs to.
pub fn holder(session: &Session) -> &str {
    session
        .metadata
        .owner_references
        .iter()
        .flatten()
        .find(|o| o.kind == "User")
        .map_or("", |o| o.name.as_str())
}

/// Keys in Secrets: issued as an operator, in the install's `namespace`, and written with the
/// person's own credentials, which `own` holds.
pub struct Issuer {
    pub operator: Client,
    pub own: Client,
    pub namespace: String,
    pub dry_run: bool,
}

impl Issuer {
    /// What `target` holds, by its key's Session.
    pub async fn held(&self, target: &KeySecret) -> Result<Held, String> {
        let found = Api::<Secret>::namespaced(self.own.clone(), &target.namespace)
            .get_opt(&target.name)
            .await
            .map_err(|e| format!("reading Secret {target}: {e}"))?;
        let key = found
            .as_ref()
            .and_then(|s| s.data.as_ref()?.get(SECRET_KEY))
            .and_then(|k| std::str::from_utf8(&k.0).ok());
        let sessions = Api::<Session>::namespaced(self.operator.clone(), &self.namespace);
        let live = match key {
            Some(key) => sessions
                .get_opt(&String::from(KeyHash::of(key.trim())))
                .await
                .map_err(|e| refusal(&e, &format!("reading the Session of {target}'s key")))?
                .filter(|s| s.metadata.deletion_timestamp.is_none() && s.spec.expiration_time.0 > Timestamp::now()),
            None => None,
        };
        Ok(Held { secret: found, live })
    }

    /// Issues a key to `user` at `label` into `target`, which holds no live key: `replacing` is
    /// the Secret as read, kept but for its key and annotations, so a change since the read fails.
    /// If the Secret can't be written, the new key closes again.
    pub async fn write(
        &self,
        target: &KeySecret,
        replacing: Option<Secret>,
        user: &str,
        label: Vec<String>,
        class: Class,
        expires: SignedDuration,
    ) -> Result<Issued, String> {
        let tags = tags(&label);
        let issued = create_key(
            self.operator.clone(),
            &self.namespace,
            user,
            label,
            class,
            expires,
            self.dry_run,
        )
        .await?;
        let sessions = Api::<Session>::namespaced(self.operator.clone(), &self.namespace);
        let close = DeleteParams {
            dry_run: self.dry_run,
            ..DeleteParams::default()
        };
        let replace = replacing.is_some();
        let mut written = replacing.unwrap_or_else(|| Secret {
            metadata: ObjectMeta {
                name: Some(target.name.clone()),
                ..ObjectMeta::default()
            },
            type_: Some("Opaque".to_owned()),
            ..Secret::default()
        });
        written
            .data
            .get_or_insert_default()
            .insert(SECRET_KEY.to_owned(), ByteString(issued.key.clone().into_bytes()));
        let annotations = written.metadata.annotations.get_or_insert_default();
        annotations.insert(ISSUER.to_owned(), self.namespace.clone());
        annotations.insert(EXPIRES.to_owned(), issued.expires_at.to_string());
        let params = PostParams {
            dry_run: self.dry_run,
            ..PostParams::default()
        };
        let secrets = Api::<Secret>::namespaced(self.own.clone(), &target.namespace);
        let wrote = if replace {
            secrets.replace(&target.name, &params, &written).await
        } else {
            secrets.create(&params, &written).await
        };
        if let Err(e) = wrote {
            let failed = match e {
                kube::Error::Api(status) if status.code == 409 => format!(
                    "Secret {target} changed since l8s read it, as when another run writes it at the same time; run again to see what it holds"
                ),
                e => format!("writing Secret {target}: {e}"),
            };
            let id = String::from(KeyHash::of(&issued.key));
            return Err(match sessions.delete(&id, &close).await {
                Ok(_) => format!("{failed}; closed the new key"),
                Err(c) => format!(
                    "{failed}; closing the new key failed too, so close it with l8s key close {id}: {}",
                    refusal(&c, "closing it")
                ),
            });
        }
        let expires_at = issued.expires_at;
        if self.dry_run {
            eprintln!(
                "Would issue a key to {user} at {tags}, expiring at {expires_at}, into Secret {target}; the dry run issued none."
            );
        } else {
            eprintln!("Issued a key to {user} at {tags}, expiring at {expires_at}, into Secret {target}.");
        }
        Ok(issued)
    }

    /// Replaces the live key in `target` with a new one for the same User, label, and class, then closes
    /// the old key at once: a Session never changes, so the old key can't be given a grace period.
    pub async fn rotate(&self, target: &KeySecret, expires: SignedDuration) -> Result<(), String> {
        let held = self.held(target).await?;
        let (Some(found), Some(old)) = (held.secret, held.live) else {
            return Err(format!(
                "Secret {target} holds no live key from {}: l8s key create --user <name> --secret {target} writes one, as does l8s connect",
                self.namespace
            ));
        };
        self.write(
            target,
            Some(found),
            holder(&old),
            old.spec.label.clone(),
            old.spec.class,
            expires,
        )
        .await?;
        let id = old.name_any();
        let close = DeleteParams {
            dry_run: self.dry_run,
            ..DeleteParams::default()
        };
        match Api::<Session>::namespaced(self.operator.clone(), &self.namespace)
            .delete(&id, &close)
            .await
        {
            Ok(_) => {}
            Err(kube::Error::Api(status)) if status.is_not_found() => {}
            Err(e) => {
                return Err(refusal(
                    &e,
                    &format!("closing the old key {id}, which works until it closes"),
                ));
            }
        }
        if self.dry_run {
            eprintln!("Would close the old key {id}.");
        } else {
            eprintln!(
                "Closed the old key {id}. Pods that read it as they started need a restart, such as kubectl -n {} rollout restart deployment.",
                target.namespace
            );
        }
        Ok(())
    }
}

/// Closes the key with `id`, or the key itself on standard input.
/// The ID of the key to close, from the key on standard input: on a terminal, after asking, with
/// what's typed or pasted never shown.
pub fn key_to_close() -> Result<String, String> {
    use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    use ratatui::crossterm::terminal;
    if !std::io::stdin().is_terminal() {
        let key = std::io::read_to_string(std::io::stdin()).map_err(|e| e.to_string())?;
        return Ok(String::from(KeyHash::of(key.trim())));
    }
    eprint!("Paste the key to close, then press Enter; it isn't shown: ");
    terminal::enable_raw_mode().map_err(|e| e.to_string())?;
    let mut key = String::new();
    let read = loop {
        match event::read() {
            Ok(Event::Paste(text)) => key.push_str(&text),
            Ok(Event::Key(pressed)) if pressed.kind == KeyEventKind::Press => match pressed.code {
                KeyCode::Enter => break Ok(()),
                KeyCode::Char('c') if pressed.modifiers.contains(KeyModifiers::CONTROL) => {
                    break Err("no key given".to_owned());
                }
                KeyCode::Char(c) => key.push(c),
                KeyCode::Backspace => drop(key.pop()),
                _ => {}
            },
            Ok(_) => {}
            Err(e) => break Err(e.to_string()),
        }
    };
    let _ = terminal::disable_raw_mode();
    eprintln!();
    read.map(|()| String::from(KeyHash::of(key.trim())))
}

pub async fn close_key(client: Client, namespace: &str, saved: &Path, id: String, dry_run: bool) -> Result<(), String> {
    let sessions = Api::<Session>::namespaced(client, namespace);
    let name = match id {
        id if is_key_id(&id) => id,
        prefix if (8..64).contains(&prefix.len()) && is_key_id(&format!("{prefix:0<64}")) => {
            let listed = sessions
                .list_metadata(&ListParams::default())
                .await
                .map_err(|e| refusal(&e, "listing keys"))?;
            let matching: Vec<String> = listed
                .into_iter()
                .filter_map(|session| session.metadata.name)
                .filter(|name| name.starts_with(&prefix))
                .collect();
            match <[String; 1]>::try_from(matching) {
                Ok([name]) => name,
                Err(matching) if matching.is_empty() => {
                    return Err(format!("no key's ID starts with {prefix}: l8s key list lists them"));
                }
                Err(matching) => {
                    return Err(format!(
                        "several keys' IDs start with {prefix}: {}; give more of the one to close",
                        matching.join(", ")
                    ));
                }
            }
        }
        _ => {
            return Err(
                "give the key's ID from l8s key list, or its first 8 characters or more, or pass the key on standard input".to_owned(),
            );
        }
    };
    let params = DeleteParams {
        dry_run,
        ..DeleteParams::default()
    };
    // Control deletes an expired key's Session itself, so a saved copy outlives it.
    match sessions.delete(&name, &params).await {
        Ok(_) => eprintln!("Closed key {name}."),
        Err(kube::Error::Api(status)) if status.is_not_found() => {
            eprintln!("Key {name} was closed already.");
        }
        Err(e) => return Err(refusal(&e, &format!("closing key {name}"))),
    }
    if dry_run {
        return Ok(());
    }
    delete_saved(saved, |_, key| String::from(KeyHash::of(key)) == name)
}

/// The kind `K`'s objects in `namespace` as the API server prints them, in the columns its custom
/// resource definition gives, as `kubectl get` lists them, with each date as an age.
pub async fn printed<K>(client: Client, namespace: &str) -> Result<String, String>
where
    K: Resource<DynamicType = ()>,
{
    let request = hyper::Request::get(K::url_path(&(), Some(namespace)))
        .header(hyper::header::ACCEPT, "application/json;as=Table;v=v1;g=meta.k8s.io")
        .body(Vec::new())
        .map_err(|e| e.to_string())?;
    let listed: Value = client
        .request(request)
        .await
        .map_err(|e| refusal(&e, &format!("listing {}", K::plural(&()))))?;
    let columns: Vec<(usize, &Value)> = listed
        .get("columnDefinitions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, column)| column.get("priority").and_then(Value::as_i64).unwrap_or(0) == 0)
        .collect();
    let now = Timestamp::now();
    let mut rows = vec![
        columns
            .iter()
            .map(|(_, column)| {
                column
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_uppercase()
            })
            .collect::<Vec<_>>(),
    ];
    for row in listed.get("rows").and_then(Value::as_array).into_iter().flatten() {
        let cells = row.get("cells").and_then(Value::as_array);
        rows.push(
            columns
                .iter()
                .map(|(at, column)| match cells.and_then(|cells| cells.get(*at)) {
                    Some(Value::String(date)) if column.get("type").and_then(Value::as_str) == Some("date") => date
                        .parse::<Timestamp>()
                        .map_or_else(|_| date.clone(), |then| age(now.duration_since(then).as_secs())),
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Null) | None => "<none>".to_owned(),
                    Some(other) => other.to_string(),
                })
                .collect(),
        );
    }
    Ok(table(&rows))
}

/// `seconds` as `kubectl get` gives an age, in its largest whole unit.
fn age(seconds: i64) -> String {
    if seconds < 120 {
        format!("{}s", seconds.max(0))
    } else if seconds < 7200 {
        format!("{}m", seconds / 60)
    } else if seconds < 172_800 {
        format!("{}h", seconds / 3600)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

pub fn tags(tags: &[String]) -> String {
    if tags.is_empty() {
        "public".to_owned()
    } else {
        tags.join(",")
    }
}

/// Rows in columns two spaces apart.
pub fn table<R: AsRef<[String]>>(rows: &[R]) -> String {
    let columns = rows.iter().map(|r| r.as_ref().len()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|i| {
            rows.iter()
                .filter_map(|r| r.as_ref().get(i))
                .map(|c| c.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    rows.iter()
        .map(|row| {
            let line: Vec<String> = row
                .as_ref()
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

/// Deletes `name`'s User, which closes all of the User's keys.
pub async fn remove_user(
    client: Client,
    namespace: &str,
    saved: &Path,
    name: &str,
    dry_run: bool,
) -> Result<(), String> {
    let params = DeleteParams {
        dry_run,
        ..DeleteParams::default()
    };
    match Api::<User>::namespaced(client, namespace).delete(name, &params).await {
        Ok(_) => eprintln!("Removed User {name}, and closed all of {name}'s keys."),
        Err(kube::Error::Api(status)) if status.is_not_found() => {
            eprintln!("User {name} was removed already, with all of {name}'s keys.");
        }
        Err(e) => return Err(refusal(&e, &format!("removing User {name}"))),
    }
    if dry_run {
        return Ok(());
    }
    delete_saved(saved, |user, _| user == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_tag_is_public_the_empty_label() {
        assert_eq!(tag("finance").unwrap(), "finance");
        assert_eq!(
            tag("public").unwrap_err(),
            "public is the empty label: leave the flag out"
        );
    }

    #[test]
    fn lifetimes_are_positive_spans_longer_than_the_clock_skew_margin() {
        assert_eq!(lifetime("90m").unwrap(), SignedDuration::from_mins(90));
        assert_eq!(lifetime("8h").unwrap(), SignedDuration::from_hours(8));
        assert_eq!(lifetime("30d").unwrap(), SignedDuration::from_hours(720));
        assert_eq!(lifetime("1d 12h").unwrap(), SignedDuration::from_hours(36));
        for bad in ["", "d", "0d", "-1d", "30", "5m", "1 month"] {
            assert!(lifetime(bad).is_err(), "{bad}");
        }
        assert_eq!(
            lifetime("30").unwrap_err(),
            "30: give a number and a unit, such as 8h or 30d"
        );
        // A malformed unit gets jiff's own reason, as a month, which has no fixed length, does.
        let malformed = lifetime("30fortnights").unwrap_err();
        assert!(
            !malformed.contains("give a number and a unit") && malformed.starts_with("30fortnights: "),
            "{malformed}"
        );
        let month = lifetime("1 month").unwrap_err();
        assert!(
            !month.contains("give a number and a unit") && month.starts_with("1 month: "),
            "{month}"
        );
    }

    #[test]
    fn a_key_saved_while_a_close_reads_the_saved_keys_stays() {
        let saved = std::env::temp_dir()
            .join(format!("l8s-saved-race-{}", std::process::id()))
            .join("lemonade");
        let _ = fs::remove_dir_all(&saved);
        save_key(&saved, "alice", "l8s-old").unwrap();
        let old = String::from(KeyHash::of("l8s-old"));
        // As another l8s key create would: it holds the lock while it replaces alice's key.
        let lock = fs::File::create(saved.with_file_name("lemonade.lock")).unwrap();
        lock.lock().unwrap();
        let closing = {
            let saved = saved.clone();
            std::thread::spawn(move || delete_saved(&saved, |_, key| String::from(KeyHash::of(key)) == old))
        };
        std::thread::sleep(std::time::Duration::from_millis(300));
        let waited = saved.join("alice").exists();
        write_private(&saved.join("alice"), b"l8s-new\n").unwrap();
        lock.unlock().unwrap();
        closing.join().unwrap().unwrap();
        let kept = fs::read_to_string(saved.join("alice"));
        fs::remove_dir_all(saved.parent().unwrap()).unwrap();
        assert!(waited, "the close deleted alice's key while another l8s held the lock");
        assert_eq!(kept.unwrap(), "l8s-new\n");
    }

    #[test]
    fn a_saved_key_is_readable_only_by_you_until_it_s_closed() {
        let saved = std::env::temp_dir()
            .join(format!("l8s-saved-keys-{}", std::process::id()))
            .join("lemonade");
        let _ = fs::remove_dir_all(&saved);
        assert_eq!(save_key(&saved, "alice", "l8s-one").unwrap(), None);
        let path = saved.join("alice");
        assert_eq!(fs::read_to_string(&path).unwrap(), "l8s-one\n");
        #[cfg(unix)]
        for (made, mode) in [
            (&path, 0o600),
            (&saved, 0o700),
            (&saved.parent().unwrap().to_owned(), 0o700),
        ] {
            assert_eq!(
                std::os::unix::fs::PermissionsExt::mode(&fs::metadata(made).unwrap().permissions()) & 0o777,
                mode,
                "{}",
                made.display()
            );
        }
        // By SID, which every language's Windows names alike: SYSTEM, Administrators, and you.
        #[cfg(windows)]
        {
            let listed = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-Command", "[Security.Principal.WindowsIdentity]::GetCurrent().User.Value; (Get-Acl -LiteralPath $env:L8S_SAVED).Access | ForEach-Object { $_.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value }"])
                .env("L8S_SAVED", &path)
                // PowerShell 7's module path, which CI's pwsh passes on, keeps Windows PowerShell from loading Get-Acl.
                .env_remove("PSModulePath")
                .output()
                .unwrap();
            let failed = String::from_utf8_lossy(&listed.stderr).into_owned();
            let listed = String::from_utf8(listed.stdout).unwrap();
            let mut sids = listed.lines();
            let you = sids.next().unwrap();
            let holders: Vec<&str> = sids.collect();
            assert!(holders.contains(&you), "{listed}{failed}");
            assert!(
                holders
                    .iter()
                    .all(|sid| [you, "S-1-5-18", "S-1-5-32-544"].contains(sid)),
                "{listed}{failed}"
            );
        }
        assert_eq!(
            save_key(&saved, "alice", "l8s-two").unwrap(),
            Some(String::from(KeyHash::of("l8s-one")))
        );
        save_key(&saved, "bob", "l8s-three").unwrap();
        let closed = String::from(KeyHash::of("l8s-two"));
        delete_saved(&saved, |_, key| String::from(KeyHash::of(key)) == closed).unwrap();
        assert!(!path.exists());
        assert!(saved.join("bob").exists());
        delete_saved(&saved, |user, _| user == "bob").unwrap();
        assert_eq!(fs::read_dir(&saved).unwrap().count(), 0);
        fs::remove_dir_all(saved.parent().unwrap()).unwrap();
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
    fn a_key_with_the_gateway_off_says_keys_need_it_and_how_to_turn_it_on() {
        // The chart grants l8s:operators its Deployment only with the gateway on, so with it off,
        // reading it is forbidden, as in the README job after Run it without the gateway.
        let off = api_error(
            r#"{"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure","message":"deployments.apps is forbidden: User \"runner\" cannot list resource \"deployments\" in API group \"apps\" in the namespace \"lemonade\"","reason":"Forbidden","details":{"group":"apps","kind":"deployments"},"code":403}"#,
        );
        assert_eq!(
            gateway_refusal(&off, "lemonade"),
            "finding the gateway in lemonade: l8s:operators may not read it, as when the gateway is off. Keys need the gateway: turn it on with l8s install --values and a file holding gateway: {enabled: true}, or helm upgrade --reset-then-reuse-values --set gateway.enabled=true. The API server said: deployments.apps is forbidden: User \"runner\" cannot list resource \"deployments\" in API group \"apps\" in the namespace \"lemonade\""
        );
        let impersonation = api_error(
            r#"{"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure","message":"groups \"l8s:operators\" is forbidden: User \"bob\" cannot impersonate resource \"groups\" in API group \"\" at the cluster scope","reason":"Forbidden","details":{"name":"l8s:operators","kind":"groups"},"code":403}"#,
        );
        assert!(gateway_refusal(&impersonation, "lemonade").contains("you may not act in l8s:operators"));
    }

    #[test]
    fn a_key_secret_is_its_namespace_and_name() {
        let target: KeySecret = "demo-app/l8s-key".parse().unwrap();
        assert_eq!(
            (target.namespace.as_str(), target.name.as_str()),
            ("demo-app", "l8s-key")
        );
        assert_eq!(target.to_string(), "demo-app/l8s-key");
        for bad in ["l8s-key", "/l8s-key", "demo-app/", "a/b/c"] {
            assert!(bad.parse::<KeySecret>().is_err(), "{bad}");
        }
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
