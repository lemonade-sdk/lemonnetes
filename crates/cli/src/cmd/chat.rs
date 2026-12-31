//! `l8s chat`: one question to a model through the gateway, with a saved key, as an app asks it.

use std::sync::Arc;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, HOST};
use hyper::{Method, Request, Uri};
use hyper_util::rt::TokioIo;
use rustls_pki_types::ServerName;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::cmd::status::{app_url, gateway_certificates, saved_key, tls_config};
use crate::config::Settings;

const NO_MODEL: &str = "this key reaches no model yet: l8s status says which engines serve which tags";

/// The gateway's refusal, as every route but `/v1/messages` answers one.
#[derive(Deserialize)]
struct Refusal {
    error: Refused,
}

#[derive(Deserialize)]
struct Refused {
    message: String,
    code: Option<String>,
    hint: Option<String>,
}

/// The gateway at its URL, with the certificate to trust and a key.
struct Gateway {
    url: Uri,
    ca: Vec<u8>,
    key: String,
    /// Whose key it is, as a refusal names it: `alice's`, or `the key's`.
    whose: String,
}

impl Gateway {
    async fn of(settings: &Settings, user: Option<&str>) -> Result<Self, String> {
        let key = saved_key(settings, user)?
            .ok_or("no key to ask with: l8s key create --user <name> saves one, or set L8S_KEY")?;
        let (url, forwarded) = app_url(settings).await?;
        let ca = match &settings.ca {
            Some(path) => std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?,
            None => gateway_certificates(settings.client(false).await?, settings).await?.0,
        };
        let url: Uri = url.parse().map_err(|e| format!("{url}: {e}"))?;
        if forwarded {
            eprintln!("l8s: asking the gateway at {url}, which l8s forward serves");
        }
        let whose = user.map_or_else(|| "the key's".to_owned(), |user| format!("{user}'s"));
        Ok(Self { url, ca, key, whose })
    }

    /// Sends `body`, or a GET without one, to `path` under the gateway's URL, and returns its
    /// answer, refusing one that isn't a success with what the gateway said.
    async fn send(&self, path: &str, body: Option<&Value>) -> Result<hyper::Response<hyper::body::Incoming>, String> {
        let host = self.url.host().ok_or("the gateway's URL has no host")?;
        let port = self.url.port_u16().unwrap_or(443);
        // An IPv6 address, as a URL holds it in brackets.
        let address = host.trim_matches(['[', ']']);
        let name = ServerName::try_from(address.to_owned()).map_err(|e| e.to_string())?;
        let connector = tokio_rustls::TlsConnector::from(Arc::new(tls_config(&self.ca)?));
        let connected = async {
            let tcp = tokio::net::TcpStream::connect((address, port)).await?;
            connector.connect(name, tcp).await
        };
        let tls = tokio::time::timeout(std::time::Duration::from_secs(10), connected)
            .await
            .map_err(|_| format!("connecting to {}: no answer in 10 s", self.url))?
            .map_err(|e| format!("connecting to {}: {e}", self.url))?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .map_err(|e| e.to_string())?;
        tokio::spawn(connection);
        let request = Request::builder()
            .method(if body.is_some() { Method::POST } else { Method::GET })
            .uri(format!("{}{path}", self.url.path().trim_end_matches('/')))
            .header(HOST, self.url.authority().map_or(host, |a| a.as_str()))
            .header(AUTHORIZATION, format!("Bearer {}", self.key))
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body.map_or_else(String::new, Value::to_string))))
            .map_err(|e| e.to_string())?;
        let answer = sender
            .send_request(request)
            .await
            .map_err(|e| format!("asking {}{path}: {e}", self.url))?;
        if answer.status().is_success() {
            return Ok(answer);
        }
        let status = answer.status();
        let said = answer
            .into_body()
            .collect()
            .await
            .map_err(|e| e.to_string())?
            .to_bytes();
        // The reason on its line, and what to do, with the code to look up, on the next.
        Err(match serde_json::from_slice::<Refusal>(&said) {
            Ok(Refusal { error }) => {
                let code = error.code.map_or_default(|code| format!(" ({code})"));
                match error.hint {
                    Some(hint) => format!(
                        "{} request was refused: {}\n  hint: {hint}{code}",
                        self.whose, error.message
                    ),
                    None => format!("{} request was refused: {}{code}", self.whose, error.message),
                }
            }
            Err(_) => format!(
                "the gateway answered {status}: {}",
                String::from_utf8_lossy(&said).trim()
            ),
        })
    }

    /// The models the key reaches, as the gateway lists them, within 10 s.
    async fn models(&self) -> Result<Vec<String>, String> {
        let listing = async {
            let answer = self.send("/models", None).await?;
            answer.into_body().collect().await.map_err(|e| e.to_string())
        };
        let listed = tokio::time::timeout(std::time::Duration::from_secs(10), listing)
            .await
            .map_err(|_| "listing the models the key reaches: no answer in 10 s".to_owned())??;
        let listed: Value = serde_json::from_slice(&listed.to_bytes()).map_err(|e| e.to_string())?;
        Ok(listed
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|model| model.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect())
    }
}

/// The server-sent events of a streamed answer, as its frames come.
#[derive(Default)]
struct Events {
    pending: Vec<u8>,
}

impl Events {
    /// The answer's text in `data`'s complete events, and the error one of them sent, if any.
    fn take(&mut self, data: &[u8]) -> (String, Option<String>) {
        let mut text = String::new();
        self.pending.extend_from_slice(data);
        // A line ends at a carriage return, a line feed, or both; the empty line between a
        // carriage return and its line feed is an event's end, which reads as nothing.
        while let Some(end) = self.pending.iter().position(|b| matches!(b, b'\r' | b'\n')) {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            let Some(event) = String::from_utf8_lossy(&line)
                .trim()
                .strip_prefix("data:")
                .and_then(|event| serde_json::from_str::<Value>(event.trim()).ok())
            else {
                continue;
            };
            if let Some(error) = event.get("error").filter(|error| !error.is_null()) {
                let said = error.get("message").and_then(Value::as_str);
                let said = said.map_or_else(|| error.to_string(), str::to_owned);
                return (text, Some(format!("the model's answer ended in an error: {said}")));
            }
            if let Some(piece) = event.pointer("/choices/0/delta/content").and_then(Value::as_str) {
                text.push_str(piece);
            }
        }
        (text, None)
    }
}

/// Prints the models `user`'s key reaches with `list`, or asks `model`, else the first the key
/// reaches, `text`, and prints the answer as it streams.
pub async fn chat(
    settings: &Settings,
    user: Option<&str>,
    model: Option<String>,
    list: bool,
    text: Option<String>,
) -> Result<(), String> {
    let gateway = Gateway::of(settings, user).await?;
    if list {
        let models = gateway.models().await?;
        if models.is_empty() {
            eprintln!("l8s: {NO_MODEL}");
        }
        for model in models {
            outln!("{model}");
        }
        return Ok(());
    }
    let text = text.ok_or("say what to ask, such as l8s chat \"Hello\"")?;
    let model = match model {
        Some(model) => model,
        None => gateway.models().await?.into_iter().next().ok_or(NO_MODEL)?,
    };
    let body = json!({"model": model, "stream": true, "messages": [{"role": "user", "content": text}]});
    let mut answer = gateway.send("/chat/completions", Some(&body)).await?.into_body();
    let mut events = Events::default();
    while let Some(frame) = answer.frame().await {
        let frame = frame.map_err(|e| e.to_string())?;
        if let Some(data) = frame.data_ref() {
            let (text, error) = events.take(data);
            out!("{text}");
            if let Some(error) = error {
                outln!();
                return Err(error);
            }
        }
    }
    outln!();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn a_gateway_that_takes_the_connection_but_never_answers_tls_is_named_within_seconds() {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        // Takes each connection and holds it open, saying nothing.
        let silent = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((tcp, _)) = listener.accept().await {
                held.push(tcp);
            }
        });
        let gateway = Gateway {
            url: format!("https://127.0.0.1:{port}/v1").parse().unwrap(),
            ca: include_bytes!("../../tests/fixtures/gateway.pem").to_vec(),
            key: "l8s-example".to_owned(),
            whose: "alice's".to_owned(),
        };
        let asked = tokio::time::timeout(std::time::Duration::from_secs(30), gateway.send("/models", None)).await;
        silent.abort();
        let Ok(Err(refused)) = asked else {
            panic!("reached it, or still waiting after 30 s");
        };
        assert!(refused.contains("no answer in 10 s"), "{refused}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_gateway_that_finishes_tls_but_never_lists_the_models_is_named_within_seconds() {
        let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let tls = rustls::ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![made.cert.der().clone()],
                rustls_pki_types::PrivateKeyDer::Pkcs8(made.signing_key.serialize_der().into()),
            )
            .unwrap();
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        // Finishes each TLS handshake, then holds the connection, sending no headers.
        let silent = tokio::spawn(async move {
            let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
            let mut held = Vec::new();
            while let Ok((tcp, _)) = listener.accept().await {
                if let Ok(stream) = acceptor.accept(tcp).await {
                    held.push(stream);
                }
            }
        });
        let gateway = Gateway {
            url: format!("https://127.0.0.1:{port}/v1").parse().unwrap(),
            ca: made.cert.pem().into_bytes(),
            key: "l8s-example".to_owned(),
            whose: "alice's".to_owned(),
        };
        let listed = tokio::time::timeout(std::time::Duration::from_secs(60), gateway.models()).await;
        silent.abort();
        let Ok(Err(refused)) = listed else {
            panic!("listed them, or still waiting after 60 s");
        };
        assert!(
            refused.starts_with("listing the models the key reaches: no answer in 10 s"),
            "{refused}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_refusal_reads_as_its_reason_then_its_hint_and_code() {
        let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let tls = rustls::ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![made.cert.der().clone()],
                rustls_pki_types::PrivateKeyDer::Pkcs8(made.signing_key.serialize_der().into()),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        // The gateway's own bodies, from its route tests, for a model no engine serves at the key's
        // tags, and for a closed key.
        for (status, body, said) in [
            (
                "403 Forbidden",
                include_str!("../../tests/fixtures/gateway-refusal-no-engine.json"),
                "alice's request was refused: no engine serves Qwen3-0.6B-GGUF at this key's tags\n  hint: use a model that /v1/models lists, or ask an operator to declare an engine for these tags, as https://github.com/lemonade-sdk/lemonnetes/blob/main/docs/playbooks/lemonade-on-kubernetes.md#give-each-person-a-key shows (no_deployment_for_label)",
            ),
            (
                "401 Unauthorized",
                include_str!("../../tests/fixtures/gateway-refusal-closed-key.json"),
                "alice's request was refused: the request has no open, unexpired key\n  hint: send one as Authorization: Bearer <key> or x-api-key: <key> (invalid_api_key)",
            ),
        ] {
            let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            let port = listener.local_addr().unwrap().port();
            let acceptor = acceptor.clone();
            let answer = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.trim_end().len(),
                body.trim_end()
            );
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut stream = acceptor.accept(tcp).await.unwrap();
                let mut asked = Vec::new();
                let mut buffer = [0; 1024];
                while !asked.windows(4).any(|w| w == b"\r\n\r\n") {
                    let read = tokio::io::AsyncReadExt::read(&mut stream, &mut buffer).await.unwrap();
                    asked.extend_from_slice(buffer.get(..read).unwrap_or_default());
                }
                tokio::io::AsyncWriteExt::write_all(&mut stream, answer.as_bytes())
                    .await
                    .unwrap();
                tokio::io::AsyncWriteExt::shutdown(&mut stream).await.unwrap();
            });
            let gateway = Gateway {
                url: format!("https://127.0.0.1:{port}/v1").parse().unwrap(),
                ca: made.cert.pem().into_bytes(),
                key: "l8s-example".to_owned(),
                whose: "alice's".to_owned(),
            };
            let refused = gateway.send("/models", None).await.unwrap_err();
            server.await.unwrap();
            assert_eq!(refused, said);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_gateway_at_an_ipv6_address_is_reached_there() {
        let Ok(listener) = tokio::net::TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, 0)).await else {
            return;
        };
        let port = listener.local_addr().unwrap().port();
        let gateway = Gateway {
            url: format!("https://[::1]:{port}/v1").parse().unwrap(),
            ca: include_bytes!("../../tests/fixtures/gateway.pem").to_vec(),
            key: "l8s-example".to_owned(),
            whose: "alice's".to_owned(),
        };
        // The gateway's half: take the connection, then close it, which fails the TLS handshake.
        let accepted = tokio::spawn(async move { listener.accept().await.is_ok() });
        let asked = gateway.send("/models", None).await;
        assert!(asked.is_err());
        let reached = tokio::time::timeout(std::time::Duration::from_secs(5), accepted).await;
        assert!(matches!(reached, Ok(Ok(true))), "{:?}", asked.err());
    }

    #[test]
    fn a_character_split_across_two_frames_prints_whole() {
        let line = "data: {\"choices\":[{\"delta\":{\"content\":\"na\u{ef}ve \u{1f34b}\"}}]}\n\n";
        let bytes = line.as_bytes();
        let split = line.find('\u{ef}').unwrap() + 1;
        let mut events = Events::default();
        let (mut printed, _) = events.take(&bytes[..split]);
        printed.push_str(&events.take(&bytes[split..]).0);
        assert_eq!(printed, "na\u{ef}ve \u{1f34b}");
    }

    #[test]
    fn events_end_their_lines_with_a_carriage_return_alone_too() {
        let mut events = Events::default();
        let answer = "data: {\"choices\":[{\"delta\":{\"content\":\"4\"}}]}\r\rdata: {\"choices\":[{\"delta\":{\"content\":\"2\"}}]}\r\n\r\n";
        assert_eq!(events.take(answer.as_bytes()), ("42".to_owned(), None));
    }

    #[test]
    fn a_chunk_whose_error_is_null_is_part_of_the_answer() {
        let mut events = Events::default();
        let answer = "data: {\"error\":null,\"choices\":[{\"delta\":{\"content\":\"4\"}}]}\n\n";
        assert_eq!(events.take(answer.as_bytes()), ("4".to_owned(), None));
    }

    #[test]
    fn an_error_the_stream_sends_after_a_200_fails_the_chat_with_its_message() {
        let mut events = Events::default();
        let answer = "data: {\"choices\":[{\"delta\":{\"content\":\"4\"}}]}\n\ndata: {\"error\":{\"code\":503,\"message\":\"server is shutting down\",\"type\":\"unavailable_error\"}}\n\ndata: [DONE]\n\n";
        assert_eq!(
            events.take(answer.as_bytes()),
            (
                "4".to_owned(),
                Some("the model's answer ended in an error: server is shutting down".to_owned())
            )
        );
    }
}
