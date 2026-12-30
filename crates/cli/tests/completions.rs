//! `l8s completions` and `l8s man`, which the release writes into the .deb and .rpm.

use std::process::{Command, Stdio};

fn l8s(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn each_shell_completes_the_subcommands() {
    for shell in ["bash", "zsh", "fish", "powershell", "elvish"] {
        let script = l8s(&["completions", shell]);
        for subcommand in ["install", "models", "key", "completions"] {
            assert!(script.contains(subcommand), "{shell} lacks {subcommand}");
        }
    }
}

#[cfg(unix)]
#[test]
fn bash_parses_its_completions() {
    let script =
        std::env::temp_dir().join(format!("l8s-test-completions-{}.bash", std::process::id()));
    std::fs::write(&script, l8s(&["completions", "bash"])).unwrap();
    let output = Command::new("bash")
        .arg("-c")
        .arg(r#"source "$1" && complete -p l8s"#)
        .arg("bash")
        .arg(&script)
        .output()
        .unwrap();
    std::fs::remove_file(&script).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).ends_with(" l8s\n"));
}

#[test]
fn a_malformed_config_json_leaves_the_completions_and_the_manual_page() {
    let dir = std::env::temp_dir().join(format!("l8s-test-broken-config-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("config/l8s")).unwrap();
    std::fs::write(dir.join("config/l8s/config.json"), "{not json").unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_l8s"))
            .args(args)
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_CACHE_HOME", dir.join("cache"))
            .env("LOCALAPPDATA", dir.join("config"))
            .output()
            .unwrap()
    };
    let status = run(&["status"]);
    let stderr = String::from_utf8_lossy(&status.stderr);
    assert!(!status.status.success());
    assert!(stderr.contains("config.json"), "{stderr}");
    for args in [&["completions", "bash"][..], &["man"]] {
        let output = run(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!output.stdout.is_empty(), "{args:?} printed nothing");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_manual_page_names_each_subcommand() {
    let page = l8s(&["man"]);
    assert!(page.contains(".TH l8s 1"), "{page}");
    for subcommand in ["install", "join", "models", "key", "completions"] {
        assert!(
            page.contains(&format!("\\fBl8s {subcommand}\\fR")),
            "the page lacks {subcommand}"
        );
    }
    // Only l8s(1) is installed, so the page names no other.
    assert!(!page.contains("(1)"), "{page}");
}

#[test]
fn a_closed_pipe_ends_the_completions_quietly() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args(["completions", "bash"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.is_empty(), "{stderr}");
}

#[test]
fn each_command_shows_the_global_flags_that_act_there() {
    for (args, shown, hidden) in [
        (
            &["completions"][..],
            &[][..],
            &["--namespace", "--dry-run"][..],
        ),
        (
            &["join"],
            &["--kubeconfig", "--dry-run"],
            &["--namespace", "--context"],
        ),
        (&["status"], &["--namespace"], &["--dry-run"]),
        (&["models", "catalog"], &["--namespace"], &["--dry-run"]),
        (&["key", "list"], &["--namespace"], &["--dry-run"]),
        (&["install"], &["--namespace", "--dry-run"], &[]),
    ] {
        let help = l8s(&[args, &["--help"]].concat());
        for flag in shown {
            assert!(help.contains(flag), "{args:?} lacks {flag}: {help}");
        }
        for flag in hidden {
            assert!(!help.contains(flag), "{args:?} shows {flag}: {help}");
        }
    }
}

#[test]
fn a_typo_gets_the_command_or_flag_it_meant() {
    for (args, tip) in [
        (
            &["install", "--modl", "x"][..],
            "a similar argument exists: '--model'",
        ),
        (&["key", "closs"], "a similar subcommand exists: 'close'"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
            .args(args)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(said.contains(tip), "{args:?}: {said}");
    }
}

#[test]
fn uninstall_s_summary_says_what_it_removes_on_linux() {
    let help = l8s(&["--help"]);
    let line = help
        .lines()
        .find(|l| l.trim_start().starts_with("uninstall "))
        .unwrap();
    assert!(
        line.contains("on Linux, also the K3s l8s set up, with its models, Users, and keys"),
        "{line}"
    );
}

#[test]
fn a_closed_pipe_or_a_full_disk_ends_without_a_panic() {
    let chart =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes");
    let catalog = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_l8s"));
        command.args(["models", "catalog", "--chart", chart.to_str().unwrap()]);
        command
    };
    let mut child = catalog()
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let closed = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&closed.stderr);
    assert!(closed.status.success() && stderr.is_empty(), "{stderr}");
    #[cfg(target_os = "linux")]
    {
        let full = catalog()
            .stdout(std::fs::File::create("/dev/full").unwrap())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&full.stderr);
        assert_eq!(full.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.starts_with("l8s: printing to standard output: "),
            "{stderr}"
        );
    }
}

#[test]
fn help_leads_newcomers_with_examples_and_the_person_before_the_operator() {
    for (args, example) in [
        (
            &["install", "--help"][..],
            "l8s install --model Qwen3-0.6B-GGUF",
        ),
        (
            &["key", "create", "--help"],
            "l8s key create --user alice --label legal",
        ),
        (&["env", "--help"], r#"eval "$(l8s env --user alice)""#),
    ] {
        let help = l8s(args);
        assert!(
            help.contains("Examples:") && help.contains(example),
            "{args:?}: {help}"
        );
    }
    let help = l8s(&["key", "create", "--help"]);
    assert!(
        help.find("--user").unwrap() < help.find("--as ").unwrap(),
        "{help}"
    );
}
