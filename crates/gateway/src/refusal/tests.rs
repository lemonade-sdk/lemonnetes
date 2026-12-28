use std::collections::BTreeSet;
use std::path::Path;

use control::policy::Label;

use super::*;

#[test]
fn refusals_map_to_the_statuses_clients_act_on() {
    for (reply, status) in [
        (
            ErrorReply::from(Denial::NoDeploymentForLabel {
                model: "m".to_owned(),
            }),
            StatusCode::FORBIDDEN,
        ),
        (
            ErrorReply::from(Denial::DeploymentNotReady {
                deployment: "d".to_owned(),
            }),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            ErrorReply::from(ErrorCode::Unavailable),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        assert_eq!(Refusal::from(reply.clone()).status, status, "{reply:?}");
    }
}

#[test]
fn a_refused_key_learns_where_its_fix_is_documented() {
    for denial in [
        Denial::NoDeploymentForLabel {
            model: "m".to_owned(),
        },
        Denial::ToolServesOtherLabel,
    ] {
        let refusal = Refusal::from(ErrorReply::from(denial));
        let (page, anchor) = refusal
            .message
            .split_once("/blob/main/")
            .and_then(|(_, rest)| rest.split_once(' '))
            .and_then(|(link, _)| link.split_once('#'))
            .expect(&refusal.message);
        let doc = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(page),
        )
        .unwrap();
        assert!(
            doc.lines()
                .filter_map(|l| l.strip_prefix("## "))
                .any(|h| h.to_lowercase().replace(' ', "-") == anchor),
            "{page} has no heading for #{anchor}"
        );
    }
}

#[test]
fn only_the_429s_and_503s_say_when_to_retry() {
    for (status, code, after) in [
        (StatusCode::SERVICE_UNAVAILABLE, "engine_busy", Some(1)),
        (StatusCode::TOO_MANY_REQUESTS, "user_bodies_busy", Some(1)),
        (StatusCode::SERVICE_UNAVAILABLE, "gateway_busy", Some(1)),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "deployment_not_ready",
            Some(5),
        ),
        (StatusCode::SERVICE_UNAVAILABLE, "node_not_ready", Some(5)),
        (StatusCode::SERVICE_UNAVAILABLE, "not_ready", Some(5)),
        (StatusCode::SERVICE_UNAVAILABLE, "unavailable", Some(5)),
        (StatusCode::BAD_REQUEST, "x", None),
        (StatusCode::UNAUTHORIZED, "x", None),
        (StatusCode::FORBIDDEN, "x", None),
        (StatusCode::BAD_GATEWAY, "x", None),
    ] {
        let refusal = Refusal::new(status, code, "m");
        assert_eq!(refusal.retry_after(), after, "{status} {code}");
    }
    assert_eq!(Refusal::invalid_key().retry_after(), None);
}

#[test]
fn an_unauthenticated_caller_learns_nothing_about_the_key() {
    for reply in [
        ErrorReply::from(ErrorCode::InvalidApiKey),
        ErrorReply::from(Denial::SessionExpired),
        ErrorReply::from(Denial::ExpiryBeyondMaximum {
            latest: "2026-12-30T00:00:00Z".to_owned(),
        }),
        ErrorReply::from(Denial::SessionClosed),
        ErrorReply::from(Denial::UserRevoked),
    ] {
        assert_eq!(Refusal::from(reply), Refusal::invalid_key().audited());
    }
}

/// The text of each argument of the call whose `(` is at `open`, split at its top-level commas.
fn arguments(text: &str, open: usize) -> Vec<&str> {
    let bytes = text.as_bytes();
    let (mut depth, mut start, mut at, mut found) = (0, open + 1, open, Vec::new());
    while at < bytes.len() {
        match bytes[at] {
            b'r' if text[at..].starts_with("r#\"") => {
                at += text[at + 3..].find("\"#").unwrap() + 4;
            }
            b'"' => {
                at += 1;
                while bytes[at] != b'"' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    found.push(&text[start..at]);
                    return found;
                }
            }
            b',' if depth == 1 => {
                found.push(&text[start..at]);
                start = at + 1;
            }
            _ => {}
        }
        at += 1;
    }
    panic!("a call at {open} doesn't close");
}

/// The codes the string literals in `argument` spell, as `"engine_busy"` or the fallback of
/// `reason.unwrap_or("denied")`.
fn spelled(argument: &str) -> impl Iterator<Item = &str> {
    argument.split('"').skip(1).step_by(2).filter(|word| {
        !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
    })
}

/// Every code a call of `new` in `source` names, directly or through a closure that passes its
/// first argument on as the code, as `unreachable("engine_timeout", ..)` does.
fn named(source: &str, new: &str) -> BTreeSet<String> {
    let mut codes = BTreeSet::new();
    for (at, _) in source.match_indices(new) {
        let code = arguments(source, at + new.len() - 1)[1].trim();
        codes.extend(spelled(code).map(str::to_owned));
        if !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            continue;
        }
        let closure = source[..at]
            .rfind(&format!("= |{code},"))
            .and_then(|end| {
                source[..end]
                    .rfind("let ")
                    .map(|start| &source[start + 4..end])
            })
            .unwrap_or_else(|| panic!("no closure passes {code} to Refusal::new"))
            .trim();
        let call = format!("{closure}(");
        for (called, _) in source.match_indices(&call) {
            let before = source[..called].bytes().last();
            if before.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':') {
                continue;
            }
            let first = arguments(source, called + closure.len())[0];
            codes.extend(spelled(first).map(str::to_owned));
        }
    }
    codes
}

/// Every denial, each after the one before, so a new variant can't compile until it's added.
fn denials() -> Vec<Denial> {
    let after = |denial: &Denial| match denial {
        Denial::UserRevoked => Some(Denial::SessionClosed),
        Denial::SessionClosed => Some(Denial::SessionExpired),
        Denial::SessionExpired => Some(Denial::ExpiryBeyondMaximum {
            latest: String::new(),
        }),
        Denial::ExpiryBeyondMaximum { .. } => Some(Denial::LabelExceedsClearance {
            requested: Label::public(),
            clearance: Label::public(),
        }),
        Denial::LabelExceedsClearance { .. } => Some(Denial::UnknownDeployment),
        Denial::UnknownDeployment => Some(Denial::DeploymentServesOtherLabel),
        Denial::DeploymentServesOtherLabel => Some(Denial::NoDeploymentForLabel {
            model: String::new(),
        }),
        Denial::NoDeploymentForLabel { .. } => Some(Denial::DeploymentServesOtherModel {
            model: String::new(),
        }),
        Denial::DeploymentServesOtherModel { .. } => Some(Denial::NodeNotReady {
            node: String::new(),
        }),
        Denial::NodeNotReady { .. } => Some(Denial::NodeNotTrusted {
            node: String::new(),
        }),
        Denial::NodeNotTrusted { .. } => Some(Denial::DeploymentNotReady {
            deployment: String::new(),
        }),
        Denial::DeploymentNotReady { .. } => Some(Denial::UnknownRequest),
        Denial::UnknownRequest => Some(Denial::RequestNotUnstarted),
        Denial::RequestNotUnstarted => Some(Denial::RequestNotStarted),
        Denial::RequestNotStarted => Some(Denial::RequestCut),
        Denial::RequestCut => Some(Denial::WatchFailing),
        Denial::WatchFailing => Some(Denial::UnknownTool),
        Denial::UnknownTool => Some(Denial::ToolServesOtherLabel),
        Denial::ToolServesOtherLabel => Some(Denial::InternetToolPublicOnly),
        Denial::InternetToolPublicOnly => None,
    };
    std::iter::successors(Some(Denial::UserRevoked), after).collect()
}

#[test]
fn the_troubleshooting_table_lists_every_code_the_gateway_refuses_with() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let reasons =
        std::fs::read_to_string(root.join("crates/control/src/policy/denial.rs")).unwrap();
    let denials = denials();
    assert_eq!(
        denials.len(),
        reasons.matches("=> \"").count(),
        "a denial is skipped"
    );
    let mut sent: BTreeSet<String> = denials
        .into_iter()
        .map(|denial| Refusal::from(ErrorReply::from(denial)).code.to_owned())
        .collect();
    let mut sources = vec![root.join("crates/gateway/src")];
    while let Some(path) = sources.pop() {
        if path.is_dir() {
            sources.extend(
                std::fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else if path.extension().is_some_and(|e| e == "rs")
            && !["tests.rs", "harness.rs"].contains(&path.file_name().unwrap().to_str().unwrap())
        {
            let source = std::fs::read_to_string(&path).unwrap();
            sent.extend(named(&source, "Refusal::new("));
            if path.ends_with("src/refusal.rs") {
                sent.extend(named(&source, "Self::new("));
            }
        }
    }
    let page = std::fs::read_to_string(root.join("docs/playbooks/troubleshooting.md")).unwrap();
    let table = page
        .split("## Errors from the gateway")
        .nth(1)
        .and_then(|rest| rest.split("\n## ").next())
        .unwrap();
    let listed: BTreeSet<&str> = table
        .lines()
        .filter_map(|row| row.split('|').nth(2))
        .flat_map(|codes| codes.split('`').skip(1).step_by(2))
        .collect();
    let missing: Vec<&String> = sent
        .iter()
        .filter(|c| !listed.contains(c.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "troubleshooting.md doesn't list {missing:?}"
    );
    for found in [
        "template_argument",
        "engine_timeout",
        "invalid_api_key",
        "node_not_ready",
    ] {
        assert!(sent.contains(found), "the scan missed {found}: {sent:?}");
    }
}
