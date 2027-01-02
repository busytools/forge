//! Reqwest builder helper that extends the TLS trust store with
//! certs from `NODE_EXTRA_CA_CERTS` (with `SSL_CERT_FILE` as fallback)
//! to match native `claude`'s TLS trust behaviour.
//!
//! Forge makes outbound HTTPS from several call sites (oauth usage
//! probe, service-status check).
//! These use reqwest, which by default trusts webpki-roots + system
//! roots only - neither covers a mitmproxy / Zscaler / Palo Alto /
//! corporate CA setup that the user has wired up via
//! `NODE_EXTRA_CA_CERTS`. The native `claude` binary (Node) honours
//! that env var unconditionally; forge needs the same behaviour for
//! interoperability with the corporate CA configurations users
//! already have running.
//!
//! Apply at every reqwest client construction site via
//! `with_extra_roots(reqwest::Client::builder().timeout(…))`.

use std::fs;
use std::sync::OnceLock;

/// Walk the extra-root env vars in order, loading the first bundle that
/// yields at least one certificate. Unset or empty variables are skipped;
/// `configured` reports whether any non-empty path was named, so a caller
/// can tell "nothing configured" from "configured but unreadable".
fn first_extra_roots(
    lookup: &dyn Fn(&str) -> Option<String>,
) -> (Option<Vec<reqwest::Certificate>>, bool) {
    let mut configured = false;
    for var in ["NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE"] {
        let Some(path) = lookup(var) else { continue };
        if path.trim().is_empty() {
            continue;
        }
        configured = true;
        if let Some((added, certs)) = load_roots(&path, var)
            && added > 0
        {
            return (Some(certs), true);
        }
    }
    (None, configured)
}

/// Read an extra-root env var from the process environment.
fn env_extra_root_path(var: &str) -> Option<String> {
    std::env::var(var).ok()
}

/// Extend a reqwest `ClientBuilder` with PEM certs from the
/// `NODE_EXTRA_CA_CERTS` env var (falls back to `SSL_CERT_FILE`).
///
/// Unset, empty, unreadable, or unparseable paths are logged as
/// `warn` and the builder is returned unchanged. This mirrors how
/// Node's TLS layer treats `NODE_EXTRA_CA_CERTS` as a best-effort
/// extension - a malformed bundle doesn't kill the program.
pub fn with_extra_roots(mut b: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    let (roots, _) = first_extra_roots(&env_extra_root_path);
    if let Some(certs) = roots {
        for cert in certs {
            b = b.add_root_certificate(cert);
        }
    }
    b
}

/// The process-wide cache behind `with_extra_roots_cached`: the resolved
/// extra roots and the lock that makes concurrent resolution single, so
/// two builds never read and log the bundle twice and a caller cannot
/// miss a root another call just cached.
struct ExtraRootsCache {
    roots: OnceLock<Option<Vec<reqwest::Certificate>>>,
    resolve: std::sync::Mutex<()>,
}

impl ExtraRootsCache {
    const fn new() -> Self {
        Self { roots: OnceLock::new(), resolve: std::sync::Mutex::new(()) }
    }

    fn roots_for(
        &self,
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> Option<Vec<reqwest::Certificate>> {
        if let Some(roots) = self.roots.get() {
            return roots.clone();
        }
        // A concurrent build waits for the one resolution and reads the
        // same outcome, so a transient failure cannot leave it building
        // a client without the cached roots.
        let _resolving = self.resolve.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(roots) = self.roots.get() {
            return roots.clone();
        }
        let (resolved, configured) = first_extra_roots(lookup);
        // Cache a found bundle, and cache the absence of any configured
        // path so an unconfigured host does not re-read the env on every
        // build. A configured path whose bundle failed to load stays
        // uncached so the next build retries.
        if resolved.is_some() || !configured {
            let _ = self.roots.set(resolved.clone());
        }
        resolved
    }
}

/// Extend a reqwest `ClientBuilder` with the same extra CA roots as
/// [`with_extra_roots`], resolved once per process behind a `OnceLock`.
/// The env is fixed at start-up and the forward leg now builds one client
/// per session, so the bundle is read and logged once per process rather
/// than on every client build. Each call clones the cached certificates
/// onto its own builder.
pub fn with_extra_roots_cached(b: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    static CACHE: ExtraRootsCache = ExtraRootsCache::new();
    with_extra_roots_cached_in(b, &env_extra_root_path, &CACHE)
}

fn with_extra_roots_cached_in(
    mut b: reqwest::ClientBuilder,
    lookup: &dyn Fn(&str) -> Option<String>,
    cache: &ExtraRootsCache,
) -> reqwest::ClientBuilder {
    if let Some(certs) = cache.roots_for(lookup) {
        for cert in certs {
            b = b.add_root_certificate(cert);
        }
    }
    b
}

/// Load one bundle from `path` (named by env `var`), returning how many
/// certificates it holds and the certificates themselves. Unreadable or
/// unparseable bundles add nothing.
fn load_roots(path: &str, var: &str) -> Option<(usize, Vec<reqwest::Certificate>)> {
    let pem = match fs::read(path) {
        Ok(pem) => pem,
        Err(error) => {
            tracing::warn!(path = %path, var, %error, "extra CA bundle unreadable");
            return None;
        }
    };
    match reqwest::Certificate::from_pem_bundle(&pem) {
        Ok(certs) => {
            let added = certs.len();
            tracing::info!(path = %path, var, added, "loaded extra CA roots into reqwest");
            Some((added, certs))
        }
        Err(error) => {
            tracing::warn!(path = %path, var, %error, "failed to parse CA bundle");
            None
        }
    }
}

/// Load one bundle into `b`, returning the builder and how many certificates
/// it added. Unreadable or unparseable bundles add nothing.
#[cfg(test)]
fn with_roots_from(
    mut b: reqwest::ClientBuilder,
    path: &str,
    var: &str,
) -> (reqwest::ClientBuilder, usize) {
    let Some((added, certs)) = load_roots(path, var) else {
        return (b, 0);
    };
    for cert in certs {
        b = b.add_root_certificate(cert);
    }
    (b, added)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The fixtures' TLS server answering `accepts` connections with
    /// 200 "ok".
    async fn fixture_server(accepts: usize) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        use std::io::BufReader;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_rustls::TlsAcceptor;
        use tokio_rustls::rustls::ServerConfig;

        let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
        let cert_path = format!("{fixtures}/server.pem");
        let key_path = format!("{fixtures}/server-key.pem");
        let certs = rustls_pemfile::certs(&mut BufReader::new(
            std::fs::File::open(&cert_path).expect("the certificate"),
        ))
        .collect::<Result<Vec<_>, _>>()
        .expect("the certificate parses");
        let key = rustls_pemfile::private_key(&mut BufReader::new(
            std::fs::File::open(&key_path).expect("the key"),
        ))
        .expect("the key parses")
        .expect("the key exists");
        // Name the provider rather than relying on a process default: the
        // workspace builds with more than one rustls provider feature.
        let config = ServerConfig::builder_with_provider(
            tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().into(),
        )
        .with_safe_default_protocol_versions()
        .expect("the protocol versions")
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("the server config");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let acceptor = TlsAcceptor::from(std::sync::Arc::new(config));
        let server = tokio::spawn(async move {
            for _ in 0..accepts {
                let (socket, _) = listener.accept().await.expect("accept");
                let mut stream = acceptor.accept(socket).await.expect("the handshake");
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await.expect("the request");
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await;
            }
        });
        (address, server)
    }

    /// The loader the production clients use adds the bundle's certificates.
    #[test]
    fn a_valid_bundle_adds_its_certificates() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/extra-root.pem");

        let (_, added) = with_roots_from(reqwest::Client::builder(), path, "NODE_EXTRA_CA_CERTS");

        assert_eq!(added, 1);
    }

    /// An unreadable bundle is best-effort, like Node's own handling.
    #[test]
    fn an_unreadable_bundle_adds_nothing() {
        let (_, added) =
            with_roots_from(reqwest::Client::builder(), "/nonexistent/ca.pem", "SSL_CERT_FILE");

        assert_eq!(added, 0);
    }

    /// The added root reaches the client: a handshake against a server using
    /// the fixture certificate succeeds only if the extra root was trusted.
    #[tokio::test]
    async fn the_extra_roots_reach_the_client() {
        use std::io::BufReader;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_rustls::TlsAcceptor;
        use tokio_rustls::rustls::ServerConfig;

        let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
        let root_path = format!("{fixtures}/extra-root.pem");
        let cert_path = format!("{fixtures}/server.pem");
        let key_path = format!("{fixtures}/server-key.pem");
        let certs = rustls_pemfile::certs(&mut BufReader::new(
            std::fs::File::open(&cert_path).expect("the certificate"),
        ))
        .collect::<Result<Vec<_>, _>>()
        .expect("the certificate parses");
        let key = rustls_pemfile::private_key(&mut BufReader::new(
            std::fs::File::open(&key_path).expect("the key"),
        ))
        .expect("the key parses")
        .expect("the key exists");
        // Name the provider rather than relying on a process default: the
        // workspace builds with more than one rustls provider feature.
        let config = ServerConfig::builder_with_provider(
            tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().into(),
        )
        .with_safe_default_protocol_versions()
        .expect("the protocol versions")
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("the server config");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let acceptor = TlsAcceptor::from(std::sync::Arc::new(config));
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("accept");
            let mut stream = acceptor.accept(socket).await.expect("the handshake");
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await.expect("the request");
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await;
        });

        let (builder, added) =
            with_roots_from(reqwest::Client::builder(), &root_path, "NODE_EXTRA_CA_CERTS");
        assert_eq!(added, 1);
        let client = builder.build().expect("the client");
        let response = client
            .get(format!("https://127.0.0.1:{}/", address.port()))
            .send()
            .await
            .expect("the extra root is trusted");

        assert_eq!(response.text().await.expect("the body"), "ok");
        server.await.expect("the server");
    }

    /// Cached roots reach every client built afterwards: the first build
    /// resolves and attaches the bundle, the second reuses the cached
    /// certificates on a fresh builder, and the bundle resolves once
    /// across builds.
    #[tokio::test]
    async fn the_cached_roots_reach_every_client() {
        let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
        let root_path = format!("{fixtures}/extra-root.pem");
        let (address, server) = fixture_server(2).await;
        let cache = ExtraRootsCache::new();
        let lookups = AtomicUsize::new(0);
        let lookup = |var: &str| {
            if var != "NODE_EXTRA_CA_CERTS" {
                return None;
            }
            lookups.fetch_add(1, Ordering::SeqCst);
            Some(root_path.clone())
        };
        for _ in 0..2 {
            let client = with_extra_roots_cached_in(reqwest::Client::builder(), &lookup, &cache)
                .build()
                .expect("the client");
            let response = client
                .get(format!("https://127.0.0.1:{}/", address.port()))
                .send()
                .await
                .expect("the extra root is trusted");
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            assert_eq!(response.text().await.expect("the body"), "ok");
        }
        assert_eq!(lookups.load(Ordering::SeqCst), 1, "the bundle resolves once across builds");
        server.await.expect("the server");
    }

    /// A configured path whose bundle fails to load stays uncached, so the
    /// next build resolves it again and a transient failure does not
    /// strand the process without its roots.
    #[tokio::test]
    async fn an_unreadable_bundle_is_retried_on_the_next_build() {
        let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
        let root_path = format!("{fixtures}/extra-root.pem");
        let cache = ExtraRootsCache::new();
        let attempts = AtomicUsize::new(0);
        let lookup = |var: &str| {
            if var != "NODE_EXTRA_CA_CERTS" {
                return None;
            }
            let attempt = attempts.fetch_add(1, Ordering::SeqCst);
            if attempt == 0 {
                Some("/nonexistent/ca.pem".to_owned())
            } else {
                Some(root_path.clone())
            }
        };
        drop(
            with_extra_roots_cached_in(reqwest::Client::builder(), &lookup, &cache)
                .build()
                .expect("the first client"),
        );
        let client = with_extra_roots_cached_in(reqwest::Client::builder(), &lookup, &cache)
            .build()
            .expect("the second client");
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            2,
            "an unreadable configured bundle is retried on the next build",
        );
        let (address, server) = fixture_server(1).await;
        let response = client
            .get(format!("https://127.0.0.1:{}/", address.port()))
            .send()
            .await
            .expect("the retried root is trusted");
        assert_eq!(response.text().await.expect("the body"), "ok");
        server.await.expect("the server");
    }
}
