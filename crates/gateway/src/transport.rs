//! The gateway's front door: TLS with a certificate read again as cert-manager renews it, a share of
//! the connections for each address they come from, and writes that must make progress.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::Watcher;
use parking_lot::{Mutex, RwLock};
use rustls::ServerConfig;
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::Sleep;
use tokio_rustls::TlsAcceptor;
use x509_cert::Certificate;
use x509_cert::der::Decode;

use crate::Gateway;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// A client gets this long to send a request's headers, so an idle connection doesn't hold a slot.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(10);

/// Serves one front-door connection over TLS until it ends, its client reads nothing for `idle`
/// while an answer waits to go out, or `watcher` says to stop.
pub async fn serve_tls(
    stream: TcpStream,
    idle: Duration,
    acceptor: &TlsAcceptor,
    gateway: Arc<Gateway>,
    watcher: Watcher,
) {
    let stream = WriteProgress::new(stream, idle);
    let Ok(Ok(tls)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await else {
        return;
    };
    let service = service_fn(move |request| gateway.clone().handle(request));
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .serve_connection(TokioIo::new(tls), service);
    match watcher.watch(connection).await {
        Err(error) if error.is_parse() => tracing::warn!(
            %error,
            "closed a connection whose request wasn't readable HTTP"
        ),
        Err(error) => tracing::debug!(%error, "a connection ended with an error"),
        Ok(()) => {}
    }
}

/// How often the files are compared with what's loaded.
const RELOAD_EVERY: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub struct Reloading {
    certificate: PathBuf,
    key: PathBuf,
    current: RwLock<Arc<CertifiedKey>>,
}

fn load(certificate: &Path, key: &Path) -> Result<Arc<CertifiedKey>, String> {
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(certificate)
        .and_then(Iterator::collect)
        .map_err(|e| format!("{}: {e}", certificate.display()))?;
    let private =
        PrivateKeyDer::from_pem_file(key).map_err(|e| format!("{}: {e}", key.display()))?;
    // A renewal can land between the two reads; a mismatched pair is refused and read again later.
    CertifiedKey::from_der(chain, private, &default_provider())
        .map(Arc::new)
        .map_err(|e| format!("{} with {}: {e}", certificate.display(), key.display()))
}

/// When `certificate` expires, in seconds since the Unix epoch, or `None` if it doesn't parse.
fn expires(certificate: &CertificateDer) -> Option<u64> {
    let parsed = Certificate::from_der(certificate).ok()?;
    Some(
        parsed
            .tbs_certificate()
            .validity()
            .not_after
            .to_unix_duration()
            .as_secs(),
    )
}

impl Reloading {
    /// When the certificate being served expires, in seconds since the Unix epoch.
    pub fn expires(&self) -> Option<u64> {
        expires(self.current.read().end_entity_cert().ok()?)
    }

    pub fn new(certificate: PathBuf, key: PathBuf) -> Result<Arc<Self>, String> {
        let current = RwLock::new(load(&certificate, &key)?);
        Ok(Arc::new(Self {
            certificate,
            key,
            current,
        }))
    }

    /// Re-reads the files every 30 s, and swaps in a changed certificate that loads.
    pub async fn watch(self: Arc<Self>) {
        let mut every = tokio::time::interval(RELOAD_EVERY);
        loop {
            every.tick().await;
            match load(&self.certificate, &self.key) {
                Ok(loaded) if loaded.cert != self.current.read().cert => {
                    *self.current.write() = loaded;
                    tracing::info!("loaded a renewed certificate");
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "kept the loaded certificate"),
            }
        }
    }

    pub fn server_config(self: &Arc<Self>) -> Result<Arc<ServerConfig>, rustls::Error> {
        let mut config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_cert_resolver(self.clone());
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }
}

impl ResolvesServerCert for Reloading {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.current.read().clone())
    }
}

pub struct WriteProgress<S> {
    inner: S,
    timeout: Duration,
    /// Since the write now waiting began to wait.
    stalled: Option<Pin<Box<Sleep>>>,
}

impl<S> WriteProgress<S> {
    pub fn new(inner: S, timeout: Duration) -> Self {
        Self {
            inner,
            timeout,
            stalled: None,
        }
    }

    /// `polled`, a write's poll, or an error once writes have waited `timeout`.
    fn progress<T>(
        &mut self,
        cx: &mut Context<'_>,
        polled: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if polled.is_ready() {
            self.stalled = None;
            return polled;
        }
        let timeout = self.timeout;
        let stalled = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(timeout)));
        if stalled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the client read nothing for the idle timeout",
            )));
        }
        Poll::Pending
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for WriteProgress<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for WriteProgress<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_write(cx, buf);
        this.progress(cx, polled)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_write_vectored(cx, bufs);
        this.progress(cx, polled)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_flush(cx);
        this.progress(cx, polled)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_shutdown(cx);
        this.progress(cx, polled)
    }
}

pub struct Sources {
    per_source: usize,
    open: Mutex<HashMap<IpAddr, usize>>,
}

/// One admitted connection; dropping it gives its source's share back.
pub struct Admitted {
    sources: Arc<Sources>,
    source: IpAddr,
}

impl Sources {
    pub fn new(per_source: usize) -> Arc<Self> {
        Arc::new(Self {
            per_source,
            open: Mutex::default(),
        })
    }

    /// Admits a connection from `source`, unless it already has its share open.
    pub fn admit(self: &Arc<Self>, source: IpAddr) -> Option<Admitted> {
        let mut open = self.open.lock();
        let count = open.entry(source).or_default();
        if *count >= self.per_source {
            return None;
        }
        *count += 1;
        Some(Admitted {
            sources: Arc::clone(self),
            source,
        })
    }
}

impl Drop for Admitted {
    fn drop(&mut self) {
        let mut open = self.sources.open.lock();
        if let Some(count) = open.get_mut(&self.source) {
            *count -= 1;
            if *count == 0 {
                open.remove(&self.source);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
