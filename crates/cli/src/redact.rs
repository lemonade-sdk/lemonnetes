//! Masking for what l8s shows from logs and messages, which people paste into issues: keys,
//! tokens, and credentials, built from what CI's failure annotations mask.

const CREDENTIAL_LINE: &str = "<a line naming a credential, redacted>";
const REDACTED: &str = "<redacted>";

/// `text` with each line naming a credential replaced, as `auth`, `authorization`, `token`,
/// `password`, or `secret` before a colon or an equals sign, in any case and in JSON, escaped JSON, or
/// JavaScript's printed objects; and masked: keys, `l8s-` or `l8s_` and 8 or more hex digits;
/// JSON Web Tokens; Hugging Face tokens; what follows a bearer, a basic, or an `api_key`; a URL's
/// user and password, as a proxy's URL holds them; and runs of 16 or more hex digits with a
/// letter among them, such as a key cut short, which byte counts and dates aren't. Names such
/// as l8s-ca stay.
pub fn redact(text: &str) -> String {
    let mut lines = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches('\n');
        if names_a_credential(body) {
            lines.push_str(CREDENTIAL_LINE);
            lines.push_str(line.get(body.len()..).unwrap_or_default());
        } else {
            lines.push_str(line);
        }
    }
    // One pass after another, as annotate.sh's sed runs its expressions, so each masks what the
    // ones before left.
    let passes: [Pass; 8] = [
        web_token,
        key,
        hugging_face,
        bearer,
        basic,
        api_key,
        userinfo,
        hex,
    ];
    passes
        .into_iter()
        .fold(lines, |text, pass| substitute(&text, pass))
}

/// Whether `line` names a credential, as redact-credentials.sh finds one and more: `auth`,
/// `authorization`, as an HTTP header, whatever its scheme, `token`, `password`, or `secret`, in
/// any case, then any backslashes, a quote, and spaces, then a colon or an equals sign.
fn names_a_credential(line: &str) -> bool {
    // ASCII's lowercase keeps every byte where it was.
    let lower = line.to_ascii_lowercase();
    ["auth", "authorization", "token", "password", "secret"]
        .iter()
        .any(|word| {
            lower.match_indices(word).any(|(at, _)| {
                let rest = lower.get(at + word.len()..).unwrap_or_default();
                let rest = rest.trim_start_matches('\\');
                let rest = rest.strip_prefix(['"', '\'']).unwrap_or(rest);
                rest.trim_start_matches(is_space).starts_with([':', '='])
            })
        })
}

/// A space within a line, as sed's `[[:space:]]` matches one.
fn is_space(c: char) -> bool {
    c != '\n' && c.is_ascii_whitespace()
}

/// Given the bytes from a point on, the length of a match there, and its replacement.
type Pass = fn(&[u8]) -> Option<(usize, String)>;

/// The length of the run at the start of `bytes` that `kind` matches.
fn run(bytes: &[u8], kind: impl Fn(u8) -> bool) -> usize {
    bytes.iter().take_while(|b| kind(**b)).count()
}

/// `text` with each match `pass` finds, leftmost first, replaced.
fn substitute(text: &str, pass: Pass) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut at = 0;
    while at < bytes.len() {
        // Every pass matches ASCII alone, so a match starts and ends between characters.
        let found = bytes
            .get(at..)
            .filter(|rest| rest.first().is_some_and(u8::is_ascii))
            .and_then(pass);
        match found {
            Some((length, replacement)) if length > 0 => {
                out.push_str(text.get(copied..at).unwrap_or_default());
                out.push_str(&replacement);
                at += length;
                copied = at;
            }
            _ => at += 1,
        }
    }
    out.push_str(text.get(copied..).unwrap_or_default());
    out
}

fn is_base64url(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// A JSON Web Token: three base64url parts, the first a JSON object's, so `eyJ`.
fn web_token(bytes: &[u8]) -> Option<(usize, String)> {
    if !bytes.starts_with(b"eyJ") {
        return None;
    }
    let mut length = 0;
    for part in 0..3 {
        let rest = bytes.get(length..)?;
        let taken = run(rest, is_base64url);
        if taken == 0 && part < 2 {
            return None;
        }
        length += taken;
        if part < 2 {
            if bytes.get(length) != Some(&b'.') {
                return None;
            }
            length += 1;
        }
    }
    Some((length, REDACTED.to_owned()))
}

fn key(bytes: &[u8]) -> Option<(usize, String)> {
    let rest = bytes
        .strip_prefix(b"l8s-")
        .or_else(|| bytes.strip_prefix(b"l8s_"))?;
    let digits = run(rest, |b| b.is_ascii_hexdigit());
    (digits >= 8).then(|| (4 + digits, REDACTED.to_owned()))
}

fn bearer(bytes: &[u8]) -> Option<(usize, String)> {
    let word = bytes
        .get(..6)
        .filter(|w| w.eq_ignore_ascii_case(b"bearer"))?;
    let rest = bytes.get(6..)?;
    let spaces = run(rest, |b| is_space(char::from(b)));
    let token = run(rest.get(spaces..)?, |b| {
        !is_space(char::from(b)) && b != b'\n'
    });
    (spaces > 0 && token > 0).then(|| {
        (
            6 + spaces + token,
            format!("{} {REDACTED}", String::from_utf8_lossy(word)),
        )
    })
}

fn api_key(bytes: &[u8]) -> Option<(usize, String)> {
    let mut at = 3;
    if !bytes.get(..at)?.eq_ignore_ascii_case(b"api") {
        return None;
    }
    if matches!(bytes.get(at), Some(b'-' | b'_')) {
        at += 1;
    }
    if !bytes.get(at..at + 3)?.eq_ignore_ascii_case(b"key") {
        return None;
    }
    at += 3;
    // A quote, escaped too, as in JSON within a JSON string.
    let quoted = |at: usize| {
        let slashes = bytes.get(at..).map_or(0, |rest| run(rest, |b| b == b'\\'));
        matches!(bytes.get(at + slashes), Some(b'"' | b'\'')).then_some(slashes + 1)
    };
    at += quoted(at).unwrap_or(0);
    at += run(bytes.get(at..)?, |b| is_space(char::from(b)));
    if !matches!(bytes.get(at), Some(b':' | b'=')) {
        return None;
    }
    at += 1;
    at += run(bytes.get(at..)?, |b| is_space(char::from(b)));
    let value = |from: usize| {
        bytes.get(from..).map_or(0, |rest| {
            run(rest, |b| {
                !matches!(b, b'"' | b'\'' | b'\\' | b',' | b'}' | b'\n') && !is_space(char::from(b))
            })
        })
    };
    let start = match quoted(at) {
        Some(taken) if value(at + taken) > 0 => at + taken,
        _ => at,
    };
    let length = value(start);
    (length > 0).then(|| {
        (
            start + length,
            format!(
                "{}{REDACTED}",
                String::from_utf8_lossy(bytes.get(..start).unwrap_or_default())
            ),
        )
    })
}

/// A URL's user and password, or token, between its `://` and its `@`.
fn userinfo(bytes: &[u8]) -> Option<(usize, String)> {
    let rest = bytes.strip_prefix(b"://")?;
    let taken = run(rest, |b| {
        !matches!(b, b'/' | b'@' | b'"' | b'\'' | b'\n') && !is_space(char::from(b))
    });
    (taken > 0 && rest.get(taken) == Some(&b'@'))
        .then(|| (3 + taken + 1, format!("://{REDACTED}@")))
}

fn hex(bytes: &[u8]) -> Option<(usize, String)> {
    let digits = run(bytes, |b| b.is_ascii_hexdigit());
    let lettered = bytes
        .get(..digits)
        .is_some_and(|run| run.iter().any(u8::is_ascii_alphabetic));
    (digits >= 16 && lettered).then(|| (digits, REDACTED.to_owned()))
}

/// A Hugging Face token, `hf_` and 30 or more letters and digits.
fn hugging_face(bytes: &[u8]) -> Option<(usize, String)> {
    let rest = bytes.strip_prefix(b"hf_")?;
    let taken = run(rest, |b| b.is_ascii_alphanumeric());
    (taken >= 30).then(|| (3 + taken, REDACTED.to_owned()))
}

/// What follows a basic outside a header line, which goes whole: a user and password in base64
/// that holds a digit, `+`, `/`, or `=`, as words such as "authentication" don't.
fn basic(bytes: &[u8]) -> Option<(usize, String)> {
    let word = bytes
        .get(..5)
        .filter(|w| w.eq_ignore_ascii_case(b"basic"))?;
    let rest = bytes.get(5..)?;
    let spaces = run(rest, |b| is_space(char::from(b)));
    let encoded_part = rest.get(spaces..)?;
    let taken = run(encoded_part, |b| {
        b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')
    });
    let encoded = encoded_part.get(..taken).is_some_and(|t| {
        t.iter()
            .any(|b| b.is_ascii_digit() || matches!(b, b'+' | b'/' | b'='))
    });
    (spaces > 0 && taken >= 8 && encoded).then(|| {
        (
            5 + spaces + taken,
            format!("{} {REDACTED}", String::from_utf8_lossy(word)),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "l8s-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn keys_tokens_and_credential_lines_are_masked_and_names_stay() {
        let jwt = "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJ4In0.c2lnbmF0dXJl";
        let log = format!(
            "issued {KEY} to the pod\n\
             Authorization: Bearer {KEY}\n\
             token {jwt} expired\n\
             x-api-key: sk-local-secret, api_key=\"quoted\"\n\
             {{\"auths\":{{\"ghcr.io\":{{\"auth\":\"Zm9vOmJhcg==\"}}}}}}\n\
             a fragment 0123abcd4567ef89 of a key, l8s_ab12cd34ef cut\n\
             the CA is l8s-ca, in Secret lemonade-gateway-tls; 1234567 stays\n"
        );
        assert_eq!(
            redact(&log),
            "issued <redacted> to the pod\n\
             <a line naming a credential, redacted>\n\
             token <redacted> expired\n\
             x-api-key: <redacted>, api_key=\"<redacted>\"\n\
             <a line naming a credential, redacted>\n\
             a fragment <redacted> of a key, <redacted> cut\n\
             the CA is l8s-ca, in Secret lemonade-gateway-tls; 1234567 stays\n"
        );
    }

    #[test]
    fn a_proxy_url_s_user_password_or_token_is_masked() {
        assert_eq!(
            redact("curl: (56) CONNECT via http://alice:hunter2@proxy.example:3128 failed\n"),
            "curl: (56) CONNECT via http://<redacted>@proxy.example:3128 failed\n"
        );
        assert_eq!(
            redact("HTTPS_PROXY=https://tok_Zm9vYmFy@proxy:3128 and https://example.com/a@b"),
            "HTTPS_PROXY=https://<redacted>@proxy:3128 and https://example.com/a@b"
        );
    }

    #[test]
    fn credentials_in_any_case_basic_and_hugging_face_tokens_are_masked() {
        let token = "hf_AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
        for line in [
            "Password: hunter2",
            "PASSWORD=hunter2",
            "REGISTRY_PASSWORD=Zx9QwErTyUiOpAsDfGhJkLzXcVbNmQwE",
            "\"token\": \"abc\"",
            "client_secret = abc",
        ] {
            assert_eq!(redact(line), CREDENTIAL_LINE, "{line}");
        }
        assert_eq!(
            redact("sent with Basic YWxpY2U6aHVudGVyMg== upstream"),
            "sent with Basic <redacted> upstream"
        );
        assert_eq!(redact(&format!("HF {token} set")), "HF <redacted> set");
        for kept in [
            "Basic authentication required",
            "max_tokens 32, n_tokens 512",
            "volume \"x\": secret \"lemonade-api-key\" not found",
        ] {
            assert_eq!(redact(kept), kept);
        }
    }

    #[test]
    fn an_authorization_header_s_value_goes_however_short() {
        // a:b and aaa:bbbcc in base64, which hold no digit and may be short.
        for value in ["Basic YTpi", "Basic YWFhOmJiYmNj", "Digest username=\"a\""] {
            for header in ["Authorization", "Proxy-Authorization", "authorization"] {
                let line = format!("> {header}: {value}");
                assert!(
                    !redact(&line).contains(value.split_once(' ').unwrap().1),
                    "{line}"
                );
            }
        }
    }

    #[test]
    fn an_api_key_in_escaped_json_goes() {
        let line = r#"body {\"api_key\":\"sk-demo-value\"} sent"#;
        assert!(!redact(line).contains("sk-demo-value"), "{}", redact(line));
    }

    #[test]
    fn numbers_and_dates_stay_and_long_hex_with_a_letter_goes() {
        let line = "need 17179869184 bytes, 2147483648 free, on 20261216";
        assert_eq!(redact(line), line);
        assert_eq!(
            redact("sha256 3a3ea51ea8a25d862b3abba1af025bc5 differs"),
            "sha256 <redacted> differs"
        );
    }

    #[test]
    fn masking_keeps_other_characters_and_a_last_line_without_its_newline() {
        assert_eq!(
            redact("José's key: l8s-deadbeefdeadbeef"),
            "José's key: <redacted>"
        );
        assert_eq!(redact("\"password\": \"x\""), CREDENTIAL_LINE);
        assert_eq!(redact("bearer\n"), "bearer\n");
        assert_eq!(redact(""), "");
    }
}
