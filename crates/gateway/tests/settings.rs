//! The gateway's settings, read from the environment as the chart renders them.

use std::process::Command;

/// What the gateway logged before it stopped, with the chart's settings and `changed` over them.
fn started_with(changed: (&str, &str)) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_l8s-gateway"))
        .env_clear()
        .envs([
            ("LEMONADE_API_KEY", "lemonade-key"),
            ("L8S_MAX_SESSION_DAYS", "30"),
            ("L8S_IDLE_TIMEOUT_SECONDS", "60"),
            ("L8S_SLOT_WAIT_SECONDS", "300"),
            ("L8S_HEADERS_TIMEOUT_SECONDS", "600"),
            ("L8S_HOLD_SECONDS", "120"),
            ("L8S_DRAIN_SECONDS", "600"),
            ("L8S_CONNECTIONS_PER_SOURCE", "64"),
            ("L8S_ENGINE_PARALLEL", "4"),
            ("L8S_POD_NAME", "l8s-gateway-0"),
        ])
        .env(changed.0, changed.1)
        .output()
        .unwrap();
    assert!(!output.status.success());
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn an_empty_or_malformed_setting_stops_the_gateway_naming_it() {
    for (changed, why) in [
        (
            ("L8S_SLOT_WAIT_SECONDS", ""),
            "L8S_SLOT_WAIT_SECONDS is unset",
        ),
        (("L8S_ENGINE_PARALLEL", ""), "L8S_ENGINE_PARALLEL is unset"),
        (("L8S_POD_NAME", ""), "L8S_POD_NAME is unset"),
        (
            ("L8S_HEADERS_TIMEOUT_SECONDS", "ten"),
            "L8S_HEADERS_TIMEOUT_SECONDS: invalid digit",
        ),
        // Past the settings, the gateway stops at its missing certificate.
        (("L8S_HOLD_SECONDS", "120"), "/etc/l8s/tls/tls.crt"),
    ] {
        let logged = started_with(changed);
        assert!(logged.contains(why), "{changed:?}: {logged}");
    }
}
