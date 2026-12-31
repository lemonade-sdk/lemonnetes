//! The code runner's settings: the first one unset, empty, or unparsed stops it, named.

use std::process::Command;

fn stopped(vars: &[(&str, &str)]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_l8s-code-runner"))
        .env_clear()
        .envs(vars.iter().copied())
        .output()
        .unwrap();
    assert!(!output.status.success());
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn a_setting_unset_empty_or_unparsed_stops_the_runner_naming_it() {
    let named = [
        ("L8S_SANDBOX_NAMESPACE", "lemonade-sandboxes"),
        ("L8S_SANDBOX_POOL", "code-runner"),
        ("L8S_RUNNER_HOSTS", "pypi.org"),
    ];
    let unset = stopped(&[]);
    assert!(unset.contains("L8S_SANDBOX_NAMESPACE is unset"), "{unset}");
    let empty = stopped(&[("L8S_SANDBOX_NAMESPACE", "")]);
    assert!(empty.contains("L8S_SANDBOX_NAMESPACE is unset"), "{empty}");
    let invalid = stopped(&[&named[..], &[("L8S_RUN_SECONDS", "soon")]].concat());
    assert!(
        invalid.contains("L8S_RUN_SECONDS: invalid digit found in string"),
        "{invalid}"
    );
    // A valid value passes, so the next setting is the one named.
    let valid = stopped(&[&named[..], &[("L8S_RUN_SECONDS", "30")]].concat());
    assert!(valid.contains("L8S_RUNS is unset"), "{valid}");
}
