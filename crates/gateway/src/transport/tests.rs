use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;

use super::*;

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
