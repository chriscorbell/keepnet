//! The hub's own HTTPS: certificate loading, a swappable certificate for
//! reloads, and an [`axum::serve::Listener`] that terminates TLS.
//!
//! Handshakes run in their own tasks with a time limit, so a slow or broken
//! client never delays the accept loop or anyone else's connection.

use crate::config::TlsConfig;
use anyhow::{Context, Result, bail};
use rustls::ServerConfig;
use rustls::crypto::CryptoProvider;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

/// How long a client gets to finish the TLS handshake.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the certificate files are checked for changes.
pub const RELOAD_POLL: Duration = Duration::from_secs(30);

/// How many handshakes may run at once. The accept loop takes a permit before
/// it accepts a connection and a handshake task holds it until the handshake
/// is done and its stream is handed over, so a flood of clients waits in the
/// kernel's accept backlog instead of piling up tasks and memory here.
pub const MAX_HANDSHAKES: usize = 256;

/// Capacity of the queue of finished handshakes that axum hasn't taken yet.
/// When it is full, handshake tasks wait for room (keeping their permit), so
/// finished sockets waiting in memory never exceed this plus
/// [`MAX_HANDSHAKES`].
const READY_QUEUE: usize = 128;

/// The `ring` crypto provider, used explicitly instead of the process-wide
/// default. (rustls deprecates this constructor because it lacks
/// post-quantum key exchange; `ring` has none to offer.)
#[allow(deprecated)]
pub fn ring_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Reads the certificate chain and private key into a [`CertifiedKey`].
///
/// Errors name the file that is at fault and say what is wrong with it.
pub fn load_certified_key(cert_path: &Path, key_path: &Path) -> Result<Arc<CertifiedKey>> {
    let cert_pem = std::fs::read(cert_path)
        .with_context(|| format!("cannot read the TLS certificate {}", cert_path.display()))?;
    let chain = CertificateDer::pem_slice_iter(&cert_pem)
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| {
            format!(
                "{} is not a valid PEM certificate file",
                cert_path.display()
            )
        })?;
    if chain.is_empty() {
        bail!(
            "{} contains no PEM certificates (expected -----BEGIN CERTIFICATE-----)",
            cert_path.display()
        );
    }

    let key_pem = std::fs::read(key_path)
        .with_context(|| format!("cannot read the TLS private key {}", key_path.display()))?;
    let key = PrivateKeyDer::from_pem_slice(&key_pem).map_err(|e| match e {
        rustls_pki_types::pem::Error::NoItemsFound => anyhow::anyhow!(
            "{} contains no PEM private key (expected PKCS#8, PKCS#1 or SEC1)",
            key_path.display()
        ),
        e => anyhow::anyhow!("{} is not a valid PEM private key: {e}", key_path.display()),
    })?;

    let provider = ring_provider();
    // `from_der` also checks that the key belongs to the certificate.
    let certified = CertifiedKey::from_der(chain, key, &provider).map_err(|e| match e {
        rustls::Error::InconsistentKeys(_) => anyhow::anyhow!(
            "the private key {} doesn't match the certificate {}",
            key_path.display(),
            cert_path.display()
        ),
        e => anyhow::anyhow!(
            "the private key {} is unusable with the certificate {}: {e}",
            key_path.display(),
            cert_path.display()
        ),
    })?;
    Ok(Arc::new(certified))
}

/// Serves the current certificate; [`CertResolver::swap`] replaces it for
/// every handshake that starts afterwards. Connections already established
/// keep the certificate they negotiated.
#[derive(Debug)]
pub struct CertResolver {
    current: RwLock<Arc<CertifiedKey>>,
}

impl CertResolver {
    pub fn new(initial: Arc<CertifiedKey>) -> Self {
        Self {
            current: RwLock::new(initial),
        }
    }

    pub fn swap(&self, next: Arc<CertifiedKey>) {
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = next;
    }
}

impl ResolvesServerCert for CertResolver {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(
            self.current
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        )
    }
}

/// Everything the hub needs to serve and reload TLS.
pub struct TlsServer {
    resolver: Arc<CertResolver>,
    acceptor: TlsAcceptor,
    paths: TlsConfig,
    /// The state of the files just before [`TlsServer::load`] read them: the
    /// reloader's baseline, so a renewal that lands during startup is noticed.
    loaded: FileStamp,
    /// Reloads that failed, for tests.
    failed_reloads: AtomicU64,
}

impl TlsServer {
    /// Loads the certificate (an error here fails hub startup).
    pub fn load(paths: &TlsConfig) -> Result<Self> {
        // Before reading: a file replaced after this point differs from it.
        let loaded = FileStamp::of(paths);
        let certified = load_certified_key(&paths.cert, &paths.key)?;
        let resolver = Arc::new(CertResolver::new(certified));
        let mut config = ServerConfig::builder_with_provider(ring_provider())
            .with_safe_default_protocol_versions()
            .context("no usable TLS protocol versions")?
            .with_no_client_auth()
            .with_cert_resolver(resolver.clone());
        // HTTP/1.1 only: WebSocket upgrades (agent connections) don't exist
        // over HTTP/2 without extended CONNECT, which the hub doesn't use.
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            resolver,
            acceptor: TlsAcceptor::from(Arc::new(config)),
            paths: paths.clone(),
            loaded,
            failed_reloads: AtomicU64::new(0),
        })
    }

    /// Re-reads the files and swaps the certificate in. On error the old
    /// certificate stays in place.
    pub fn reload(&self) -> Result<()> {
        match load_certified_key(&self.paths.cert, &self.paths.key) {
            Ok(next) => {
                self.resolver.swap(next);
                Ok(())
            }
            Err(e) => {
                self.failed_reloads.fetch_add(1, Ordering::Relaxed);
                Err(e)
            }
        }
    }

    /// The state of the files when the certificate was first loaded.
    pub fn loaded_stamp(&self) -> &FileStamp {
        &self.loaded
    }

    /// The files this server reloads from.
    pub fn paths(&self) -> &TlsConfig {
        &self.paths
    }

    /// Wraps `listener` so accepted connections are TLS streams.
    pub fn listener(&self, listener: TcpListener) -> TlsListener {
        TlsListener::new(listener, self.acceptor.clone())
    }
}

/// What identifies a version of the certificate files, for change polling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStamp {
    cert: Option<(SystemTime, u64)>,
    key: Option<(SystemTime, u64)>,
}

impl FileStamp {
    pub fn of(paths: &TlsConfig) -> Self {
        let stamp = |p: &Path| {
            let meta = std::fs::metadata(p).ok()?;
            Some((meta.modified().ok()?, meta.len()))
        };
        Self {
            cert: stamp(&paths.cert),
            key: stamp(&paths.key),
        }
    }
}

/// Polls the certificate files every `every` and reloads when they change,
/// starting from the state they were in when the server loaded them. A failed
/// reload keeps the old certificate, logs why, and is retried on every poll
/// until it works (the files may only be half written, or briefly unreadable).
/// Stops when `shutdown` is cancelled.
pub fn spawn_reloader(
    server: Arc<TlsServer>,
    every: Duration,
    shutdown: tokio_util::sync::CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut seen = server.loaded_stamp().clone();
        let mut failed = false;
        let mut tick = tokio::time::interval(every);
        tick.tick().await; // the first tick is immediate
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = tick.tick() => {}
            }
            // Stamp before reading, so a change during the read is seen next time.
            let now = FileStamp::of(server.paths());
            if now == seen && !failed {
                continue;
            }
            seen = now;
            match server.reload() {
                Ok(()) if failed => {
                    failed = false;
                    tracing::info!(
                        "reloaded the TLS certificate (the earlier failure is resolved)"
                    );
                }
                Ok(()) => tracing::info!("reloaded the TLS certificate (the files changed)"),
                Err(e) if failed => {
                    tracing::debug!("the TLS certificate reload failed again: {e:#}")
                }
                Err(e) => {
                    failed = true;
                    tracing::error!(
                        "the TLS certificate files changed but reloading failed; still serving the previous certificate (retrying every {}s): {e:#}",
                        every.as_secs().max(1)
                    );
                }
            }
        }
    })
}

/// A certificate verifier that accepts anything. Used only by
/// [`probe_session`], a liveness probe against the hub's own listen address
/// on this machine: it proves the hub answers, and sends no secrets, so
/// there is nothing for a man in the middle to gain. Never use it elsewhere.
#[derive(Debug)]
struct AcceptAnyCert(Arc<CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AcceptAnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &rustls_pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls_pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// How long [`probe_session`] may take in all.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The address a probe on this machine connects to for a hub listening on
/// `listen`: loopback when it listens on every interface.
pub fn probe_addr(listen: SocketAddr) -> SocketAddr {
    let ip = match listen.ip() {
        ip if ip.is_unspecified() => match ip {
            std::net::IpAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
            std::net::IpAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
        },
        ip => ip,
    };
    SocketAddr::new(ip, listen.port())
}

/// `keepnet-hub healthcheck`: asks the local hub for `GET /api/v1/session`
/// and succeeds on HTTP 200. Speaks TLS when `config.tls` is set, without
/// verifying the certificate (see [`AcceptAnyCert`]). Fails with the reason.
pub async fn probe_session(config: &crate::Config) -> Result<()> {
    let addr = probe_addr(config.listen);
    if addr.port() == 0 {
        bail!("listen port is 0: there is no fixed port to check");
    }
    let tls = config.tls.is_some();
    let scheme = if tls { "https" } else { "http" };
    tokio::time::timeout(PROBE_TIMEOUT, probe_inner(addr, tls))
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "no answer from {scheme}://{addr} within {}s",
                PROBE_TIMEOUT.as_secs()
            )
        })?
        .with_context(|| format!("the hub at {scheme}://{addr} isn't healthy"))
}

async fn probe_inner(addr: SocketAddr, tls: bool) -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let tcp = TcpStream::connect(addr).await.context("cannot connect")?;
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAccept: application/json\r\nUser-Agent: keepnet-hub-healthcheck\r\n\r\n",
        keepnet_proto::routes::SESSION
    );
    let mut io: Box<dyn AsyncReadWrite> = if tls {
        let provider = ring_provider();
        let config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .context("no usable TLS protocol versions")?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyCert(provider)))
            .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        let name = rustls_pki_types::ServerName::IpAddress(addr.ip().into());
        Box::new(
            connector
                .connect(name, tcp)
                .await
                .context("TLS handshake failed")?,
        )
    } else {
        Box::new(tcp)
    };
    io.write_all(request.as_bytes())
        .await
        .context("cannot send the request")?;
    // The status line is all that's needed; it arrives in the first bytes.
    let mut head = Vec::with_capacity(256);
    let mut buf = [0u8; 256];
    while !head.windows(2).any(|w| w == b"\r\n") && head.len() < 2048 {
        let n = io
            .read(&mut buf)
            .await
            .context("cannot read the response")?;
        if n == 0 {
            break;
        }
        head.extend_from_slice(&buf[..n]);
    }
    let line = String::from_utf8_lossy(&head);
    let line = line.lines().next().unwrap_or("").trim();
    let mut parts = line.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some(v), Some("200")) if v.starts_with("HTTP/") => Ok(()),
        (Some(v), Some(code)) if v.starts_with("HTTP/") => {
            bail!(
                "GET {} answered {code}, expected 200",
                keepnet_proto::routes::SESSION
            )
        }
        _ if line.is_empty() => bail!("the connection closed without an HTTP response"),
        _ => bail!("not an HTTP response: {line:?}"),
    }
}

trait AsyncReadWrite: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> AsyncReadWrite for T {}

/// An axum listener that completes a TLS handshake on every accepted
/// connection, in background tasks, and hands out only the finished ones.
pub struct TlsListener {
    local_addr: io::Result<SocketAddr>,
    ready: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    acceptor_task: tokio::task::JoinHandle<()>,
}

impl TlsListener {
    fn new(listener: TcpListener, acceptor: TlsAcceptor) -> Self {
        let local_addr = listener.local_addr();
        let (tx, ready) = mpsc::channel(READY_QUEUE);
        let permits = Arc::new(Semaphore::new(MAX_HANDSHAKES));
        let acceptor_task = tokio::spawn(accept_loop(listener, acceptor, tx, permits));
        Self {
            local_addr,
            ready,
            acceptor_task,
        }
    }
}

impl Drop for TlsListener {
    fn drop(&mut self) {
        // Stops accepting; handshakes already running finish on their own
        // (they're time-limited) and are dropped when the channel is gone.
        self.acceptor_task.abort();
    }
}

async fn accept_loop(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    tx: mpsc::Sender<(TlsStream<TcpStream>, SocketAddr)>,
    permits: Arc<Semaphore>,
) {
    loop {
        // Wait for room before accepting: excess clients queue in the kernel.
        let Ok(permit) = permits.clone().acquire_owned().await else {
            return;
        };
        let (tcp, peer) = match listener.accept().await {
            Ok(pair) => pair,
            Err(e) => {
                handle_accept_error(e).await;
                continue;
            }
        };
        let acceptor = acceptor.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            let _permit = permit; // released when the handshake task ends
            match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await {
                Ok(Ok(stream)) => {
                    let _ = tx.send((stream, peer)).await;
                }
                Ok(Err(e)) => tracing::debug!("TLS handshake with {peer} failed: {e}"),
                Err(_) => tracing::debug!(
                    "TLS handshake with {peer} timed out after {}s",
                    HANDSHAKE_TIMEOUT.as_secs()
                ),
            }
        });
    }
}

/// Mirrors axum's own TCP listener: a client that hung up before we
/// accepted it is nothing to log; anything else (usually running out of file
/// descriptors) is logged and we back off for a second.
async fn handle_accept_error(e: io::Error) {
    if matches!(
        e.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
    ) {
        return;
    }
    tracing::error!("accept error: {e}");
    tokio::time::sleep(Duration::from_secs(1)).await;
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.ready.recv().await {
            Some(pair) => pair,
            // The accept task only ends if it panics; never busy-loop.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        match &self.local_addr {
            Ok(a) => Ok(*a),
            Err(e) => Err(io::Error::new(e.kind(), e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_pems(dir: &Path, names: &[&str]) -> TlsConfig {
        let ck = rcgen::generate_simple_self_signed(
            names.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        )
        .unwrap();
        let cert = dir.join("cert.pem");
        let key = dir.join("key.pem");
        std::fs::write(&cert, ck.cert.pem()).unwrap();
        std::fs::write(&key, ck.signing_key.serialize_pem()).unwrap();
        TlsConfig { cert, key }
    }

    #[test]
    fn loads_a_good_pair_and_names_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        let good = write_pems(dir.path(), &["localhost"]);
        load_certified_key(&good.cert, &good.key).unwrap();

        let err =
            |cert: &Path, key: &Path| format!("{:#}", load_certified_key(cert, key).err().unwrap());
        let missing = dir.path().join("missing.pem");
        let e = err(&missing, &good.key);
        assert!(
            e.contains("cannot read the TLS certificate") && e.contains("missing.pem"),
            "{e}"
        );
        let e = err(&good.cert, &missing);
        assert!(
            e.contains("cannot read the TLS private key") && e.contains("missing.pem"),
            "{e}"
        );

        // A key where the certificate should be, and vice versa.
        let e = err(&good.key, &good.key);
        assert!(e.contains("contains no PEM certificates"), "{e}");
        let e = err(&good.cert, &good.cert);
        assert!(e.contains("contains no PEM private key"), "{e}");

        let garbage = dir.path().join("garbage.pem");
        std::fs::write(
            &garbage,
            "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
        )
        .unwrap();
        let e = err(&good.cert, &garbage);
        assert!(e.contains("garbage.pem"), "{e}");

        // A valid key that belongs to another certificate.
        let other = tempfile::tempdir().unwrap();
        let other = write_pems(other.path(), &["localhost"]);
        let e = err(&good.cert, &other.key);
        assert!(e.contains("doesn't match"), "{e}");
    }

    fn fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/tls")
            .join(name)
    }

    #[test]
    fn loads_pkcs1_and_sec1_keys() {
        // Real keys in the two legacy encodings (rcgen only writes PKCS#8).
        for (cert, key) in [
            ("rsa-pkcs1.crt", "rsa-pkcs1.key"),
            ("ec-sec1.crt", "ec-sec1.key"),
        ] {
            let pem = std::fs::read_to_string(fixture(key)).unwrap();
            assert!(
                pem.contains("BEGIN RSA PRIVATE KEY") || pem.contains("BEGIN EC PRIVATE KEY"),
                "{key} isn't a PKCS#1 or SEC1 key"
            );
            load_certified_key(&fixture(cert), &fixture(key))
                .unwrap_or_else(|e| panic!("{key}: {e:#}"));
        }
        // Each key belongs to its own certificate only.
        let e = load_certified_key(&fixture("rsa-pkcs1.crt"), &fixture("ec-sec1.key"))
            .err()
            .unwrap();
        assert!(format!("{e:#}").contains("doesn't match"), "{e:#}");
    }

    #[test]
    fn reload_swaps_and_a_failed_reload_keeps_the_old_pair() {
        let dir = tempfile::tempdir().unwrap();
        let paths = write_pems(dir.path(), &["localhost"]);
        let server = TlsServer::load(&paths).unwrap();
        let before = server.resolver.current.read().unwrap().cert[0].clone();

        write_pems(dir.path(), &["localhost", "second.example.lan"]);
        server.reload().unwrap();
        let after = server.resolver.current.read().unwrap().cert[0].clone();
        assert_ne!(before, after);

        std::fs::write(&paths.key, "not a key").unwrap();
        assert!(server.reload().is_err());
        assert_eq!(server.resolver.current.read().unwrap().cert[0], after);
    }

    #[tokio::test]
    async fn the_reloader_picks_up_changed_files_and_survives_bad_ones() {
        let dir = tempfile::tempdir().unwrap();
        let paths = write_pems(dir.path(), &["localhost"]);
        let server = Arc::new(TlsServer::load(&paths).unwrap());
        let first = server.resolver.current.read().unwrap().cert[0].clone();
        let stop = tokio_util::sync::CancellationToken::new();
        let task = spawn_reloader(server.clone(), Duration::from_millis(20), stop.clone());

        let changed = |server: &TlsServer, from: &CertificateDer<'static>| {
            server.resolver.current.read().unwrap().cert[0] != *from
        };
        // Make sure the new files differ in length or mtime from the old.
        tokio::time::sleep(Duration::from_millis(50)).await;
        write_pems(dir.path(), &["localhost", "second.example.lan"]);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !changed(&server, &first) {
            assert!(std::time::Instant::now() < deadline, "no reload");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let second = server.resolver.current.read().unwrap().cert[0].clone();

        std::fs::write(&paths.key, "garbage").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(server.resolver.current.read().unwrap().cert[0], second);

        stop.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("reloader stops")
            .unwrap();
    }

    #[tokio::test]
    async fn the_reloader_notices_a_change_made_after_the_load() {
        // A renewal that lands between the load and the reloader's start (a
        // slow startup) must not be swallowed by a late baseline.
        let dir = tempfile::tempdir().unwrap();
        let paths = write_pems(dir.path(), &["localhost"]);
        let server = Arc::new(TlsServer::load(&paths).unwrap());
        let first = server.resolver.current.read().unwrap().cert[0].clone();
        assert_eq!(*server.loaded_stamp(), FileStamp::of(&paths));

        write_pems(dir.path(), &["localhost", "renewed.example.lan"]);
        let stop = tokio_util::sync::CancellationToken::new();
        let task = spawn_reloader(server.clone(), Duration::from_millis(20), stop.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while server.resolver.current.read().unwrap().cert[0] == first {
            assert!(std::time::Instant::now() < deadline, "no reload");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        stop.cancel();
        task.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_reload_is_retried_until_it_works() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let paths = write_pems(dir.path(), &["localhost"]);
        let server = Arc::new(TlsServer::load(&paths).unwrap());
        let first = server.resolver.current.read().unwrap().cert[0].clone();

        // The new pair arrives with a key nobody can read yet. Only the
        // permissions change later, not the mtime or size, so the files'
        // stamp stays the same while the reloader keeps failing.
        let next = dir.path().join("next");
        std::fs::create_dir(&next).unwrap();
        let staged = write_pems(&next, &["localhost", "renewed.example.lan"]);
        std::fs::set_permissions(&staged.key, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&staged.key).is_ok() {
            return; // running as root: permissions don't stop it
        }

        let stop = tokio_util::sync::CancellationToken::new();
        let task = spawn_reloader(server.clone(), Duration::from_millis(20), stop.clone());
        std::fs::rename(&staged.key, &paths.key).unwrap();
        std::fs::rename(&staged.cert, &paths.cert).unwrap();

        // Several failures with no further change to the files.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while server.failed_reloads.load(Ordering::Relaxed) < 4 {
            assert!(std::time::Instant::now() < deadline, "no retries");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(server.resolver.current.read().unwrap().cert[0], first);

        std::fs::set_permissions(&paths.key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while server.resolver.current.read().unwrap().cert[0] == first {
            assert!(
                std::time::Instant::now() < deadline,
                "the failed reload was never retried"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        stop.cancel();
        task.await.unwrap();
    }

    #[test]
    fn probe_addresses() {
        let a = |s: &str| probe_addr(s.parse().unwrap()).to_string();
        assert_eq!(a("0.0.0.0:7340"), "127.0.0.1:7340");
        assert_eq!(a("[::]:7340"), "[::1]:7340");
        assert_eq!(a("192.0.2.10:7340"), "192.0.2.10:7340");
        assert_eq!(a("[::1]:80"), "[::1]:80");
    }

    #[test]
    fn file_stamp_changes_with_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = write_pems(dir.path(), &["localhost"]);
        let a = FileStamp::of(&paths);
        assert_eq!(a, FileStamp::of(&paths));
        std::fs::write(&paths.key, "x").unwrap();
        assert_ne!(a, FileStamp::of(&paths));
    }
}
