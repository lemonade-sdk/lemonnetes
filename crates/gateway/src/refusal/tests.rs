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
