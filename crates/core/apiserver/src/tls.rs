//! Server TLS with certificate files read again when they change.
//!
//! Each handshake checks the files' modification time and size. When they changed, they are
//! read again and new connections get the new certificate; open connections are unaffected.
//! If the new files cannot be used, the last good certificate stays and a warning is logged.

use std::{fmt, path::PathBuf, sync::Arc};

use rustls::{
    ServerConfig,
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use tokio_rustls::TlsAcceptor;

use crate::files;

/// The *ring* crypto provider, as in `mola-store-postgres`. rustls 0.23.48 deprecates it for
/// lacking post-quantum key exchange; it is kept to avoid aws-lc-rs and its C build.
#[allow(deprecated, reason = "see above")]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Server certificate and key files, in PEM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerTls {
    /// The certificate chain, server certificate first.
    pub cert_file: PathBuf,
    pub key_file: PathBuf,
}

impl ServerTls {
    /// Reads the files now, so bad files fail at startup.
    pub(crate) fn acceptor(&self) -> Result<TlsAcceptor, String> {
        let resolver = Resolver(files::Reloading::new(
            vec![self.cert_file.clone(), self.key_file.clone()],
            load,
        )?);
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(resolver));
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(TlsAcceptor::from(Arc::new(config)))
    }
}

fn load(paths: &[PathBuf]) -> Result<Arc<CertifiedKey>, String> {
    let (cert, key) = (&paths[0], &paths[1]);
    let chain = CertificateDer::pem_file_iter(cert)
        .and_then(|it| it.collect::<Result<Vec<_>, _>>())
        .map_err(|e| format!("{}: {e}", cert.display()))?;
    if chain.is_empty() {
        return Err(format!("{}: no certificates", cert.display()));
    }
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| format!("{}: {e}", key.display()))?;
    let certified =
        CertifiedKey::from_der(chain, key, &provider()).map_err(|e| format!("certificate and key: {e}"))?;
    Ok(Arc::new(certified))
}

struct Resolver(files::Reloading<Arc<CertifiedKey>>);

impl fmt::Debug for Resolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Resolver")
    }
}

impl ResolvesServerCert for Resolver {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some((*self.0.get()).clone())
    }
}
