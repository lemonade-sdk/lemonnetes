//! `l8s chat`: one question to a model through the gateway, with a saved key, as an app asks it.

use std::io::Write as _;
use std::sync::Arc;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, HOST};
use hyper::{Method, Request, Uri};
use hyper_util::rt::TokioIo;
use rustls_pki_types::ServerName;
use serde_json::{Value, json};

use crate::cmd::status::{app_url, gateway_certificates, saved_key, tls_config};
use crate::config::Settings;

/// The gateway at its URL, with the certificate to trust and a key.
struct Gateway {
    url: Uri,
    ca: Vec<u8>,
    key: String,
}

impl Gateway {
    async fn of(settings: &Settings, user: Option<&str>) -> Result<Self, String> {
        let key = saved_key(settings, user)?
            .ok_or("no key to ask with: l8s key create --user <name> saves one, or set L8S_KEY")?;
        let (url, forwarded) = app_url(settings).await?;
        let ca = match &settings.ca {
            Some(path) => std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?,
            None => {
                gateway_certificates(settings.client(false).await?, settings)
                    .await?
                    .0
            }
        };
        let url: Uri = url.parse().map_err(|e| format!("{url}: {e}"))?;
        if forwarded {
            eprintln!("l8s: asking the gateway at {url}, which l8s forward serves");
        }
        Ok(Self { url, ca, key })
    }

    /// Sends `body`, or a GET without one, to `path` under the gateway's URL, and returns its
    /// answer, refusing one that isn't a success with what the gateway said.
    async fn send(
        &self,
        path: &str,
        body: Option<&Value>,
    ) -> Result<hyper::Response<hyper::body::Incoming>, String> {
        let host = self.url.host().ok_or("the gateway's URL has no host")?;
        let port = self.url.port_u16().unwrap_or(443);
        let tcp = tokio::net::TcpStream::connect((host, port))
            .await
            .map_err(|e| format!("connecting to {}: {e}", self.url))?;
        let name = ServerName::try_from(host.trim_matches(['[', ']']).to_owned())
            .map_err(|e| e.to_string())?;
        let tls = tokio_rustls::TlsConnector::from(Arc::new(tls_config(&self.ca)?))
            .connect(name, tcp)
            .await
            .map_err(|e| format!("connecting to {}: {e}", self.url))?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .map_err(|e| e.to_string())?;
        tokio::spawn(connection);
        let request = Request::builder()
            .method(if body.is_some() {
                Method::POST
            } else {
                Method::GET
            })
            .uri(format!("{}{path}", self.url.path().trim_end_matches('/')))
            .header(HOST, self.url.authority().map_or(host, |a| a.as_str()))
            .header(AUTHORIZATION, format!("Bearer {}", self.key))
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(
                body.map_or_else(String::new, Value::to_string),
            )))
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
            .map_err(|e| e.to_string())?;
        Err(format!(
            "the gateway answered {status}: {}",
            String::from_utf8_lossy(&said.to_bytes()).trim()
        ))
    }

    /// The models the key reaches, as the gateway lists them.
    async fn models(&self) -> Result<Vec<String>, String> {
        let answer = self.send("/models", None).await?;
        let listed = answer
            .into_body()
            .collect()
            .await
            .map_err(|e| e.to_string())?;
        let listed: Value =
            serde_json::from_slice(&listed.to_bytes()).map_err(|e| e.to_string())?;
        Ok(listed
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|model| model.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect())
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
        for model in gateway.models().await? {
            println!("{model}");
        }
        return Ok(());
    }
    let text = text.ok_or("say what to ask, such as l8s chat \"Hello\"")?;
    let model = match model {
        Some(model) => model,
        None => gateway.models().await?.into_iter().next().ok_or(
            "this key reaches no model yet: l8s status says which engines serve which tags",
        )?,
    };
    let body =
        json!({"model": model, "stream": true, "messages": [{"role": "user", "content": text}]});
    let mut answer = gateway
        .send("/chat/completions", Some(&body))
        .await?
        .into_body();
    let mut pending = String::new();
    let mut out = std::io::stdout();
    while let Some(frame) = answer.frame().await {
        let frame = frame.map_err(|e| e.to_string())?;
        let Some(data) = frame.data_ref() else {
            continue;
        };
        pending.push_str(&String::from_utf8_lossy(data));
        while let Some((line, rest)) = pending.split_once('\n') {
            if let Some(event) = line.trim().strip_prefix("data:").map(str::trim)
                && let Ok(event) = serde_json::from_str::<Value>(event)
                && let Some(piece) = event
                    .pointer("/choices/0/delta/content")
                    .and_then(Value::as_str)
            {
                write!(out, "{piece}")
                    .and_then(|()| out.flush())
                    .map_err(|e| e.to_string())?;
            }
            pending = rest.to_owned();
        }
    }
    println!();
    Ok(())
}
