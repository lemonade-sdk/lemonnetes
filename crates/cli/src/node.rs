//! `l8s node add`, `trust`, and `untrust`: a host joins through a token made for it, then serves,
//! trusted for the tags a cluster admin names, and for no other.

use std::time::{Duration, Instant};

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{ConfigMap, Node};
use k8s_openapi::jiff::{SignedDuration, Timestamp};
use kube::Api;
use serde::{Deserialize, Serialize};

use crate::config::{RELEASE_VERSION, Settings};
use crate::grow::HOST_KIND;
use crate::hardware::HARDWARE;
use crate::install::{Options, installed, upgrade_with};
use crate::join::{JOIN_ID, check_node_name, issue};
use crate::plan::{Kube, Plan, Step};

/// The label that trusts a host for a tag's data, under the prefix `NodeRestriction` keeps from its
/// own kubelet.
pub const TAG: &str = "node-restriction.kubernetes.io/l8s-tag-";
/// The `ConfigMap`, in kube-system, which only cluster admins may write, of each admitted host's
/// admission, by Node name: l8s install gives a kind, and so engines, to those hosts alone.
pub const ADMITTED: &str = "l8s-admitted-hosts";
const ADMITTED_NAMESPACE: &str = "kube-system";

/// What admits a host: the join ID its Node reported, and that Node's UID, so a Node made again
/// under its name, which may report the same ID, needs admitting again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Admission {
    pub join_id: String,
    pub uid: String,
}

impl Admission {
    /// `node`'s admission, if it reported a join ID.
    pub fn of(node: &Node) -> Option<Self> {
        Some(Self {
            join_id: node.metadata.annotations.as_ref()?.get(JOIN_ID)?.clone(),
            uid: node.metadata.uid.clone()?,
        })
    }
}

/// The admitted hosts' admissions, by Node name; an entry l8s didn't write admits nothing.
pub async fn admitted(client: kube::Client) -> Result<BTreeMap<String, Admission>, String> {
    Ok(Api::<ConfigMap>::namespaced(client, ADMITTED_NAMESPACE)
        .get_opt(ADMITTED)
        .await
        .map_err(|e| format!("reading ConfigMap {ADMITTED_NAMESPACE}/{ADMITTED}: {e}"))?
        .and_then(|map| map.data)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(name, text)| Some((name, serde_json::from_str(&text).ok()?)))
        .collect())
}

/// What to say of `unadmitted`, Nodes that joined with no cluster admin admitting them, if any.
pub fn unadmitted_note(unadmitted: &[String]) -> Option<String> {
    let one = unadmitted.len() == 1;
    (!unadmitted.is_empty()).then(|| {
        format!(
            "{} joined, but no cluster admin admitted {}, so {} nothing: l8s node admit <name> admits a host joined with a token of l8s node token",
            unadmitted.join(", "),
            if one { "it" } else { "them" },
            if one { "it serves" } else { "they serve" },
        )
    })
}

/// A step that admits Node `name` with `admission`, or with none, no longer does.
fn admit(name: &str, admission: Option<Admission>) -> Step {
    Step::Kube(Kube::Admit {
        namespace: ADMITTED_NAMESPACE.to_owned(),
        config_map: ADMITTED.to_owned(),
        node: name.to_owned(),
        admission,
    })
}

/// How long a host may take to join once its token expires: K3s's download and start.
const JOIN_AFTER: Duration = Duration::from_mins(10);

/// Refuses a tag no node label can hold, as the chart does.
fn check_tag(tag: &str) -> Result<(), String> {
    let fits = !tag.is_empty()
        && tag.len() <= 55
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && tag
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && tag
            .bytes()
            .last()
            .is_some_and(|b| b.is_ascii_alphanumeric());
    if fits {
        Ok(())
    } else {
        Err(format!(
            "tag {tag} can't be in a node label: a tag is at most 55 letters, digits, '-', '_', and '.', starting and ending with a letter or digit"
        ))
    }
}

/// Whether `node` came through the token with `join_id`, made at `since`: `None` while it hasn't
/// reported yet, and refused if it reports another token's ID or registered before the token.
pub fn came_through(node: &Node, join_id: &str, since: Timestamp) -> Result<Option<()>, String> {
    let name = node.metadata.name.as_deref().unwrap_or_default();
    let created = node.metadata.creation_timestamp.as_ref().map(|time| time.0);
    if created.is_none_or(|created| created < since - SignedDuration::from_secs(1)) {
        return Err(format!(
            "Node {name} registered before l8s node add made its token, so it didn't join through it: l8s labels nothing"
        ));
    }
    match node
        .metadata
        .annotations
        .as_ref()
        .and_then(|annotations| annotations.get(JOIN_ID))
    {
        None => Ok(None),
        Some(id) if id == join_id => Ok(Some(())),
        Some(_) => Err(format!(
            "Node {name} joined through another token than the one l8s node add made for it, so l8s labels nothing: remove it with kubectl delete node {name}, and add it again"
        )),
    }
}

/// Waits, saying so every half minute, for `ttl` and `JOIN_AFTER` more, for Node `name` to join
/// through the token with `join_id`, made at `since`, and returns its admission.
async fn wait_to_join(
    nodes: &Api<Node>,
    name: &str,
    join_id: &str,
    since: Timestamp,
    ttl: SignedDuration,
) -> Result<Admission, String> {
    let started = Instant::now();
    let deadline = Duration::try_from(ttl).unwrap_or_default() + JOIN_AFTER;
    let mut said = Instant::now();
    loop {
        if let Some(node) = nodes
            .get_opt(name)
            .await
            .map_err(|e| format!("reading Node {name}: {e}"))?
            && came_through(&node, join_id, since)?.is_some()
            && let Some(admission) = Admission::of(&node)
        {
            return Ok(admission);
        }
        if started.elapsed() > deadline {
            return Err(format!(
                "{name} hasn't joined through its token in {}: once it has, l8s node admit {name} admits it, and l8s node trust {name} <tag> trusts it",
                crate::live::wait(deadline)
            ));
        }
        if said.elapsed() > Duration::from_secs(30) {
            eprintln!(
                "l8s: waiting for {name} to join, for at most {} more",
                crate::live::wait(deadline.saturating_sub(started.elapsed()))
            );
            said = Instant::now();
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// On the K3s server: a token for Node `name`, the `l8s join` command that uses it, then once the
/// host has joined through it, the host trusted for `trust`, labeled its kind, and served on.
pub async fn add(
    settings: &Settings,
    name: &str,
    trust: &[String],
    ttl: SignedDuration,
    dry_run: bool,
) -> Result<(), String> {
    check_node_name(name)?;
    for tag in trust {
        check_tag(tag)?;
    }
    let client = settings.client(false).await?;
    let nodes: Api<Node> = Api::all(client);
    if nodes
        .get_opt(name)
        .await
        .map_err(|e| format!("reading Node {name}: {e}"))?
        .is_some()
    {
        return Err(format!(
            "Node {name} is already in the cluster, so a host joining as {name} couldn't be told from it: pick another name, or remove it first with kubectl delete node {name}"
        ));
    }
    let since = Timestamp::now();
    let Some(token) = issue(settings, ttl, Some(name), dry_run).await? else {
        println!(
            "\nThen l8s prints l8s join's command for {name}, waits for {name} to join through it, trusts it for {}, labels its kind, and serves on it, as l8s install does.",
            if trust.is_empty() {
                "no tag".to_owned()
            } else {
                trust.join(", ")
            }
        );
        return Ok(());
    };
    let line = serde_json::to_string(&token).map_err(|e| e.to_string())?;
    eprintln!(
        "l8s: on {name}, run this, within {ttl:#}; it holds a token that joins the cluster, so keep it from others:"
    );
    println!("printf '%s\\n' '{line}' | l8s join --name {name}");
    let admission = wait_to_join(&nodes, name, &token.join_id, since, ttl).await?;
    eprintln!("l8s: {name} joined.");
    Plan(vec![admit(name, Some(admission))])
        .run(settings)
        .await?;
    let mut steps: Vec<Step> = trust
        .iter()
        .map(|tag| {
            Step::Kube(Kube::LabelNode {
                node: name.to_owned(),
                label: format!("{TAG}{tag}"),
                value: "true".to_owned(),
            })
        })
        .collect();
    if !installed(settings)? {
        Plan(steps).run(settings).await?;
        eprintln!(
            "l8s: {name} is admitted{}, and l8s install, once it installs Lemonnetes, serves on it.",
            if trust.is_empty() {
                String::new()
            } else {
                format!(" and trusted for {}", trust.join(", "))
            }
        );
        return Ok(());
    }
    let options = Options::default();
    match crate::grow::grow(&options, settings).await? {
        Some(grow) => {
            steps.extend(crate::grow::plan(&grow, &options, settings, RELEASE_VERSION)?.0);
        }
        None => {
            return Err(format!(
                "{name} joined, but l8s found no kind to make of it: run l8s install, which says why"
            ));
        }
    }
    Plan(steps).run(settings).await?;
    eprintln!(
        "l8s: serving on {name}{}.",
        if trust.is_empty() {
            ", with untagged engines".to_owned()
        } else {
            format!(", trusted for {}", trust.join(", "))
        }
    );
    Ok(())
}

/// Trusts Node `name` for `tag`'s data, or with `untrust`, no longer, then upgrades the release,
/// which places or removes that tag's engines there; control stops sending a removed tag's
/// requests there at once, before the upgrade.
pub async fn trust(
    settings: &Settings,
    name: &str,
    tag: &str,
    untrust: bool,
    dry_run: bool,
) -> Result<(), String> {
    check_tag(tag)?;
    let label = format!("{TAG}{tag}");
    let mut steps = vec![Step::Kube(if untrust {
        Kube::UnlabelNode {
            node: name.to_owned(),
            label,
        }
    } else {
        Kube::LabelNode {
            node: name.to_owned(),
            label,
            value: "true".to_owned(),
        }
    })];
    steps.extend(upgrade_with(settings, RELEASE_VERSION, std::iter::empty::<String>())?.0);
    let plan = Plan(steps);
    if dry_run {
        print!("{plan}");
        return Ok(());
    }
    plan.run(settings).await?;
    eprintln!(
        "l8s: {name} is {} for {tag}.",
        if untrust {
            "no longer trusted"
        } else {
            "trusted"
        }
    );
    Ok(())
}

/// Stops serving on Node `name`: removes its kind and every tag label, so control sends it no
/// request from then on, and its report, so l8s install doesn't make it a host again, then
/// upgrades, which removes its Lemonade; its K3s agent stays for you to remove.
pub async fn remove(settings: &Settings, name: &str, dry_run: bool) -> Result<(), String> {
    let node = Api::<Node>::all(settings.client(false).await?)
        .get_opt(name)
        .await
        .map_err(|e| format!("reading Node {name}: {e}"))?
        .ok_or_else(|| format!("no Node {name}: kubectl get nodes lists them"))?;
    let labels = node.metadata.labels.unwrap_or_default();
    let mut steps: Vec<Step> = labels
        .keys()
        .filter(|label| label.starts_with(TAG) || label.as_str() == HOST_KIND)
        .map(|label| {
            Step::Kube(Kube::UnlabelNode {
                node: name.to_owned(),
                label: label.clone(),
            })
        })
        .collect();
    steps.push(admit(name, None));
    steps.extend([HARDWARE, JOIN_ID].map(|annotation| {
        Step::Kube(Kube::UnannotateNode {
            node: name.to_owned(),
            annotation: annotation.to_owned(),
        })
    }));
    steps.extend(upgrade_with(settings, RELEASE_VERSION, std::iter::empty::<String>())?.0);
    let plan = Plan(steps);
    if dry_run {
        print!("{plan}");
        return Ok(());
    }
    plan.run(settings).await?;
    eprintln!(
        "l8s: {name} serves nothing now. To take it out of the cluster, on {name} run sudo /usr/local/bin/k3s-agent-uninstall.sh, then here kubectl delete node {name}."
    );
    Ok(())
}

/// Admits Node `name`, which joined with `l8s join` through a token of `l8s node token`, then gives
/// it a kind and serves on it, as l8s install does; trust it for tags with `trust`.
pub async fn admit_joined(settings: &Settings, name: &str, dry_run: bool) -> Result<(), String> {
    let node = Api::<Node>::all(settings.client(false).await?)
        .get_opt(name)
        .await
        .map_err(|e| format!("reading Node {name}: {e}"))?
        .ok_or_else(|| format!("no Node {name}: kubectl get nodes lists them"))?;
    let reported = node
        .metadata
        .annotations
        .as_ref()
        .is_some_and(|annotations| annotations.contains_key(HARDWARE));
    let (Some(admission), true) = (Admission::of(&node), reported) else {
        return Err(format!(
            "Node {name} didn't join with l8s join, which reports its hardware and its token's ID: join it with l8s node add, or give hostKinds in values and label it yourself"
        ));
    };
    let admit = Plan(vec![admit(name, Some(admission))]);
    if dry_run {
        print!("{admit}");
        println!(
            "\nThen l8s gives {name} a kind of its hardware and serves on it, as l8s install does."
        );
        return Ok(());
    }
    admit.run(settings).await?;
    let options = Options::default();
    let Some(grow) = crate::grow::grow(&options, settings).await? else {
        return Err(format!(
            "{name} is admitted, but l8s found no kind to make of it: run l8s install, which says why"
        ));
    };
    crate::grow::plan(&grow, &options, settings, RELEASE_VERSION)?
        .run(settings)
        .await?;
    eprintln!(
        "l8s: {name} is admitted and serves untagged engines; trust it for a tag with l8s node trust {name} <tag>."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(created: &str, id: Option<&str>) -> Node {
        let mut annotations = serde_json::Map::new();
        if let Some(id) = id {
            annotations.insert(JOIN_ID.to_owned(), id.into());
        }
        serde_json::from_value(serde_json::json!({
            "metadata": {"name": "host-2", "creationTimestamp": created, "annotations": annotations},
        }))
        .unwrap()
    }

    #[test]
    fn a_host_counts_only_once_it_reports_this_token_s_id_and_registered_after_it() {
        let since: Timestamp = "2026-12-16T12:00:00Z".parse().unwrap();
        let id = "01234567890123456789012345678901";
        assert_eq!(
            came_through(&node("2026-12-16T12:01:00Z", None), id, since),
            Ok(None)
        );
        assert_eq!(
            came_through(&node("2026-12-16T12:01:00Z", Some(id)), id, since),
            Ok(Some(()))
        );
        let other = came_through(
            &node(
                "2026-12-16T12:01:00Z",
                Some("10987654321098765432109876543210"),
            ),
            id,
            since,
        )
        .unwrap_err();
        assert!(other.contains("another token"), "{other}");
        let before = came_through(&node("2026-12-16T11:00:00Z", Some(id)), id, since).unwrap_err();
        assert!(before.contains("registered before"), "{before}");
    }

    #[test]
    fn a_tag_is_one_a_node_label_can_hold() {
        check_tag("finance").unwrap();
        check_tag("finance.eu-2").unwrap();
        for bad in ["", "finance/eu", "-finance", &"a".repeat(56)] {
            assert!(check_tag(bad).is_err(), "{bad}");
        }
    }
}
