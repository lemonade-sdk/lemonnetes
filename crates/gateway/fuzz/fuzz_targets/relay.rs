//! Lemonade's metrics, as two engine Services answer them, the second after the first NUL: every
//! sample the relay gives carries its Service and, beside it, only labels it keeps, each once.

#![no_main]

use std::collections::BTreeSet;

use gateway::relay::{LEMONADE_LABELS, relay};
use libfuzzer_sys::fuzz_target;

const SERVICES: [&str; 2] = ["lemonade-a", "lemonade-b"];

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let (first, second) = text.split_once('\0').unwrap_or((text, ""));
    let relayed = relay(&[(SERVICES[0], first), (SERVICES[1], second)]);
    for line in relayed.lines().filter(|line| !line.starts_with("# ")) {
        let (_, mut rest) = line.split_once('{').expect("a sample has labels");
        let mut named = BTreeSet::new();
        loop {
            if rest.starts_with('}') {
                break;
            }
            rest = rest.strip_prefix(',').unwrap_or(rest);
            let (label, quoted) = rest.split_once("=\"").expect("a label has a quoted value");
            let mut escaped = false;
            let (close, _) = quoted
                .char_indices()
                .find(|&(_, c)| {
                    let closes = c == '"' && !escaped;
                    escaped = c == '\\' && !escaped;
                    closes
                })
                .expect("a label's value is closed");
            if named.is_empty() {
                assert_eq!(label, "engine_service", "{line}");
                assert!(SERVICES.contains(&&quoted[..close]), "{line}");
            } else {
                assert!(LEMONADE_LABELS.contains(&label), "{label} in {line}");
            }
            assert!(named.insert(label), "{label} twice in {line}");
            rest = &quoted[close + 1..];
        }
    }
});
