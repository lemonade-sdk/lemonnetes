use std::io;
use std::sync::Arc;
use std::time::Duration;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hyper_util::server::graceful::GracefulShutdown;
use rustls::pki_types::pem::PemObject;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;
use tokio_rustls::client::TlsStream;

use crate::Config;

use super::*;
use crate::harness::*;

/// A client of the gateway's front door, with a small receive buffer, that has sent a chat
/// request with the header lines `head` and `body`.
async fn client(
    gateway: &Arc<Gateway>,
    stall: Duration,
    head: &str,
    body: &str,
) -> (TlsStream<TcpStream>, GracefulShutdown) {
    let (address, connector, graceful) = front_door(gateway, stall).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(4096).unwrap();
    let mut client = connector
        .connect(
            rustls::pki_types::ServerName::try_from("localhost").unwrap(),
            socket.connect(address).await.unwrap(),
        )
        .await
        .unwrap();
    let length = body.len();
    let request = format!(
        "POST /v1/chat/completions HTTP/1.1\r\n{head}Content-Length: {length}\r\n\r\n{body}"
    );
    client.write_all(request.as_bytes()).await.unwrap();
    (client, graceful)
}

#[test]
fn a_certificates_expiry_is_its_not_after() {
    let certificate = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/certificate.pem");
    let der = CertificateDer::from_pem_file(certificate).unwrap();
    // notAfter=Nov  6 21:16:46 2126 GMT, as openssl x509 -enddate reads it.
    assert_eq!(expires(&der), Some(4_949_673_406));
    assert_eq!(
        expires(&CertificateDer::from(vec![0x30, 0x03, 0x02, 0x01, 0x01])),
        None
    );
}

#[test]
fn a_key_read_from_another_renewal_than_its_certificate_is_refused() {
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new())
        .unwrap();
    let key = std::env::temp_dir().join(format!("l8s-tls-test-{}.key", std::process::id()));
    std::fs::write(
        &key,
        format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            STANDARD.encode(pkcs8.as_ref())
        ),
    )
    .unwrap();
    let certificate = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/certificate.pem");
    let refused = load(&certificate, &key);
    std::fs::remove_file(&key).unwrap();
    let error = refused.err().unwrap();
    assert!(error.contains("KeyMismatch"));
}

#[tokio::test(start_paused = true)]
async fn a_write_fails_once_it_waits_the_timeout_and_slow_progress_never_fails() {
    let timeout = Duration::from_secs(60);
    let (mut client, server) = tokio::io::duplex(64);
    let mut written = WriteProgress::new(server, timeout);
    let reading = tokio::spawn(async move {
        let mut read = [0u8; 64];
        for _ in 0..4 {
            tokio::time::sleep(timeout / 2).await;
            client.read_exact(&mut read).await.unwrap();
        }
        client
    });
    let started = Instant::now();
    written.write_all(&[b'a'; 256]).await.unwrap();
    assert!(
        started.elapsed() > timeout,
        "slower than the timeout, but never stalled as long"
    );
    let _client = reading.await.unwrap();

    let stalled = Instant::now();
    let error = written.write_all(&[b'a'; 256]).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(stalled.elapsed(), timeout);
}

#[tokio::test]
async fn a_flush_and_a_shutdown_reach_the_stream_beneath() {
    let (mut client, server) = tokio::io::duplex(64);
    let mut written =
        WriteProgress::new(tokio::io::BufWriter::new(server), Duration::from_secs(60));
    written.write_all(b"the answer's last bytes").await.unwrap();
    written.flush().await.unwrap();
    let mut read = [0u8; 23];
    let within = Duration::from_secs(5);
    tokio::time::timeout(within, client.read_exact(&mut read))
        .await
        .expect("the flush sent them")
        .unwrap();
    assert_eq!(&read, b"the answer's last bytes");
    written.shutdown().await.unwrap();
    let mut rest = Vec::new();
    let ended = tokio::time::timeout(within, client.read_to_end(&mut rest)).await;
    assert_eq!(ended.expect("the shutdown ended it").unwrap(), 0);
}

#[test]
fn one_source_using_up_its_share_leaves_others_theirs() {
    let sources = Sources::new(2);
    let busy: IpAddr = "192.0.2.1".parse().unwrap();
    let other: IpAddr = "192.0.2.2".parse().unwrap();
    let first = sources.admit(busy).unwrap();
    let _second = sources.admit(busy).unwrap();
    assert!(sources.admit(busy).is_none());
    let _theirs = sources.admit(other).unwrap();
    drop(first);
    assert!(sources.admit(busy).is_some());
}

#[tokio::test(start_paused = true)]
async fn the_readmes_hello_is_answered_after_a_slow_load_in_many_small_writes() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    // As Windows PowerShell's Set-Content writes hello.json, with CRLF, and curl.exe sends it.
    let head = format!(
        "Host: localhost:13308\r\nUser-Agent: curl/8.13.0\r\nAccept: */*\r\nAuthorization: Bearer {KEY}\r\nContent-Type: application/json\r\n"
    );
    let body = "{\"model\": \"Qwen3-0.6B\", \"messages\": [{\"role\": \"user\", \"content\": \"Hello\"}]}\r\n";
    let (mut client, _graceful) = client(&gateway, IDLE, &head, body).await;
    let mut sent = engine.take().await;
    // Lemonade loads the model before it answers, then sends its answer a few bytes at a time.
    tokio::time::sleep(Duration::from_secs(300)).await;
    let answer = r#"{"model":"x","object":"chat.completion","choices":[{"message":{"role":"assistant","content":"Hello!"}}],"timings":{"cache_n":0}}"#;
    let whole = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
        answer.len()
    );
    for piece in whole.as_bytes().chunks(7) {
        sent.socket.write_all(piece).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut given = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let n = client.read(&mut buffer).await.unwrap();
        given.extend_from_slice(&buffer[..n]);
        if n == 0 || given.ends_with(b"}") {
            break;
        }
    }
    let given = String::from_utf8(given).unwrap();
    assert!(given.starts_with("HTTP/1.1 200 OK\r\n"), "{given}");
    assert!(given.contains(r#""object":"chat.completion""#), "{given}");
    assert!(!given.contains("cache_n"), "{given}");
}

#[test]
fn a_header_line_that_isnt_http_is_answered_with_an_empty_400_and_logged_at_warn_with_why() {
    let lines = logged(|log| async move {
        // A carriage return left at the key's end, and a UTF-8 byte order mark before the line.
        for header in [
            format!("Authorization: Bearer {KEY}\r\r\n"),
            format!("\u{feff}Authorization: Bearer {KEY}\r\n"),
        ] {
            let (world, _engine) = World::alice();
            let gateway = world.gateway(config());
            let head =
                format!("Host: localhost:13308\r\n{header}Content-Type: application/json\r\n");
            let (mut client, _graceful) = client(&gateway, IDLE, &head, CHAT).await;
            let mut given = String::new();
            client.read_to_string(&mut given).await.unwrap();
            assert!(
                given.starts_with("HTTP/1.1 400 Bad Request\r\n")
                    && given.contains("\r\nconnection: close\r\n")
                    && given.contains("\r\ncontent-length: 0\r\n")
                    && given.ends_with("\r\n\r\n"),
                "{given}"
            );
        }
        let lines = || {
            String::from_utf8_lossy(&log.0.lock().unwrap())
                .lines()
                .count()
        };
        for _ in 0..100 {
            if lines() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    assert!(!lines.contains(KEY), "{lines}");
    let warned: Vec<Value> = lines
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|line: &Value| line["level"] == "WARN")
        .collect();
    assert_eq!(warned.len(), 2, "{lines}");
    for line in warned {
        assert_eq!(
            line["fields"]["error"], "invalid HTTP header parsed",
            "{line}"
        );
    }
}

#[tokio::test]
async fn a_client_that_stops_reading_a_stream_loses_its_connection_and_its_engines_slot() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let stall = Duration::from_secs(1);
    let head = format!(
        "host: gateway\r\nauthorization: Bearer {KEY}\r\ncontent-type: application/json\r\n"
    );
    let body = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#;
    let (mut client, graceful) = client(&gateway, stall, &head, body).await;
    // The engine streams without end, far past every buffer; the client reads none of it.
    let mut streaming = engine.take().await.socket;
    let engine_wrote = tokio::spawn(async move {
        let event = format!(
            "data: {{\"choices\": [{{\"delta\": {{\"content\": \"{}\"}}}}]}}\n\n",
            "x".repeat(200)
        );
        let mut written = streaming
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")
            .await;
        while written.is_ok() {
            written = streaming.write_all(event.as_bytes()).await;
        }
        written.unwrap_err()
    });
    let started = Instant::now();
    let ((status, _), ()) = tokio::join!(
        called(&gateway, post("/v1/chat/completions", KEY, CHAT)),
        async {
            let sent = engine.take().await;
            let waited = started.elapsed();
            assert!(waited >= stall && waited < stall * 5, "{waited:?}");
            sent.json(r#"{"model": "x", "choices": [{"message": {"content": "42"}}]}"#)
                .await;
        }
    );
    assert_eq!(status, http::StatusCode::OK);
    let mut rest = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut rest)).await;
    assert!(read.is_ok(), "the gateway closed the connection");
    engine_wrote.await.unwrap();
    drop(graceful);
}

/// The gateway behind `serve_tls` on a free port of 127.0.0.1, with the CLI's test
/// certificate and `stall` as its write timeout, a client that trusts it, and the shutdown its
/// connection watches.
async fn front_door(
    gateway: &Arc<Gateway>,
    stall: Duration,
) -> (
    std::net::SocketAddr,
    tokio_rustls::TlsConnector,
    hyper_util::server::graceful::GracefulShutdown,
) {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../cli/tests/fixtures");
    let certificate = crate::transport::Reloading::new(
        fixtures.join("gateway.pem"),
        fixtures.join("gateway.key"),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(certificate.server_config().unwrap());
    let front = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = front.local_addr().unwrap();
    let graceful = hyper_util::server::graceful::GracefulShutdown::new();
    let watcher = graceful.watcher();
    let serving = Arc::clone(gateway);
    tokio::spawn(async move {
        let (stream, _) = front.accept().await.unwrap();
        crate::transport::serve_tls(stream, stall, &acceptor, serving, watcher).await;
    });
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(
            rustls::pki_types::CertificateDer::from_pem_file(fixtures.join("gateway.pem")).unwrap(),
        )
        .unwrap();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(
        rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth(),
    ));
    (address, connector, graceful)
}
