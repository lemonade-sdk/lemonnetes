//! `l8s env` with a key, in each shell's syntax.

use std::fs;
use std::process::Command;

#[test]
fn env_sets_the_models_and_the_tools_urls_in_both_shells() {
    let dir = std::env::temp_dir().join(format!("l8s-test-env-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let key = dir.join("key.txt");
    fs::write(&key, "l8s-example\n").unwrap();
    let l8s = |shell: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_l8s"))
            .args([
                "env",
                "--shell",
                shell,
                "--gateway-url",
                "https://192.0.2.10:13308/v1",
            ])
            .args(["--ca", "ca.pem", "--key-file"])
            .arg(&key)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let sh = l8s("sh");
    let powershell = l8s("powershell");
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        sh,
        "export OPENAI_BASE_URL='https://192.0.2.10:13308/v1'\n\
         export L8S_MCP_URL='https://192.0.2.10:13308/mcp'\n\
         export OPENAI_API_KEY='l8s-example'\n\
         export L8S_CA='ca.pem'\n\
         export NODE_EXTRA_CA_CERTS='ca.pem'\n"
    );
    assert!(
        powershell
            .lines()
            .any(|line| line == "$env:L8S_MCP_URL = 'https://192.0.2.10:13308/mcp'"),
        "{powershell}"
    );
}
