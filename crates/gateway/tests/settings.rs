//! The gateway's settings, read from the environment as the chart renders them.

use std::process::Command;

/// What the gateway logged before it stopped, with `slot_wait` and `headers` set as given.
fn started_with(slot_wait: &str, headers: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_l8s-gateway"))
        .env_clear()
        .env("LEMONADE_API_KEY", "lemonade-key")
        .env("L8S_MAX_SESSION_DAYS", "30")
        .env("L8S_SLOT_WAIT_SECONDS", slot_wait)
        .env("L8S_HEADERS_TIMEOUT_SECONDS", headers)
        .output()
        .unwrap();
    assert!(!output.status.success());
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn an_empty_setting_takes_its_default_and_a_malformed_one_stops_the_gateway() {
    // Past the settings, the gateway stops at its missing certificate.
    let empty = started_with("", "");
    assert!(empty.contains("the gateway stopped"), "{empty}");
    assert!(!empty.contains("_SECONDS"), "{empty}");
    let malformed = started_with("300", "ten");
    assert!(
        malformed.contains("L8S_HEADERS_TIMEOUT_SECONDS: invalid digit"),
        "{malformed}"
    );
}
