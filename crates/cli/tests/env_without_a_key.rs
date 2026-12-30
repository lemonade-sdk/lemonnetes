//! `l8s env` with no key, as when the `l8s key create` before it failed.

use std::process::Command;

#[test]
fn env_sets_nothing_in_powershell_without_a_key_but_still_prints_sh_s_lines() {
    let empty = std::env::temp_dir().join(format!("l8s-test-env-none-{}", std::process::id()));
    let l8s = |shell: &str| {
        Command::new(env!("CARGO_BIN_EXE_l8s"))
            .args([
                "env",
                "--shell",
                shell,
                "--gateway-url",
                "https://192.0.2.10:13308/v1",
                "--ca",
                "ca.pem",
            ])
            .env_remove("L8S_KEY")
            .env("XDG_CONFIG_HOME", &empty)
            .env("XDG_CACHE_HOME", &empty)
            .env("LOCALAPPDATA", &empty)
            .output()
            .unwrap()
    };
    let powershell = l8s("powershell");
    assert!(!powershell.status.success());
    assert_eq!(String::from_utf8_lossy(&powershell.stdout), "");
    assert_eq!(
        String::from_utf8_lossy(&powershell.stderr),
        "l8s: no key for OPENAI_API_KEY: l8s key create --user <name> saves one, or set $env:L8S_KEY\n"
    );
    let sh = l8s("sh");
    assert!(sh.status.success());
    assert_eq!(
        String::from_utf8_lossy(&sh.stdout),
        "export OPENAI_BASE_URL='https://192.0.2.10:13308/v1'\nexport L8S_MCP_URL='https://192.0.2.10:13308/mcp'\nexport L8S_CA='ca.pem'\nexport NODE_EXTRA_CA_CERTS='ca.pem'\n"
    );
}

#[test]
fn env_gives_the_mcp_url_beside_v1_even_after_a_trailing_slash() {
    let empty = std::env::temp_dir().join(format!("l8s-test-env-slash-{}", std::process::id()));
    let sh = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args([
            "env",
            "--shell",
            "sh",
            "--gateway-url",
            "https://192.0.2.10:13308/v1/",
            "--ca",
            "ca.pem",
        ])
        .env_remove("L8S_KEY")
        .env("XDG_CONFIG_HOME", &empty)
        .env("XDG_CACHE_HOME", &empty)
        .env("LOCALAPPDATA", &empty)
        .output()
        .unwrap();
    assert!(sh.status.success());
    assert!(
        String::from_utf8_lossy(&sh.stdout)
            .contains("export L8S_MCP_URL='https://192.0.2.10:13308/mcp'\n")
    );
}

#[test]
fn chat_asks_nothing_without_a_key() {
    let empty = std::env::temp_dir().join(format!("l8s-test-chat-none-{}", std::process::id()));
    let chat = Command::new(env!("CARGO_BIN_EXE_l8s"))
        .args([
            "chat",
            "Hello",
            "--gateway-url",
            "https://192.0.2.10:13308/v1",
        ])
        .env_remove("L8S_KEY")
        .env("XDG_CONFIG_HOME", &empty)
        .env("XDG_CACHE_HOME", &empty)
        .env("LOCALAPPDATA", &empty)
        .output()
        .unwrap();
    assert!(!chat.status.success());
    assert_eq!(String::from_utf8_lossy(&chat.stdout), "");
    assert_eq!(
        String::from_utf8_lossy(&chat.stderr),
        "l8s: no key to ask with: l8s key create --user <name> saves one, or set L8S_KEY\n"
    );
}
