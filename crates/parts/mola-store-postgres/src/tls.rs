//! TLS for database connections, with certificate files read again when they change.
//!
//! Every new connection checks the files' modification time and size. When they changed, the
//! files are read again and later connections use them; connections already open keep the
//! old ones until they are replaced (see `Config::max_lifetime`). If the new files cannot be
//! used, for example while they are half written, the last good ones stay in use and the
//! files are read again on the next connection.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_postgres::tls::MakeTlsConnect;
use tokio_postgres_rustls::MakeRustlsConnect;

/// TLS settings. The server certificate is always checked: it must chain to a trusted CA
/// and name the host connected to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tls {
    /// PEM file with the CA certificates to trust. Without it, the operating system's
    /// trusted certificates are used.
    pub ca_file: Option<PathBuf>,
    /// PEM file with the client certificate chain, for servers that ask for one. Needs
    /// `key_file`.
    pub cert_file: Option<PathBuf>,
    /// PEM file with the client certificate's private key. Needs `cert_file`.
    pub key_file: Option<PathBuf>,
}

impl Tls {
    fn files(&self) -> impl Iterator<Item = &Path> {
        [&self.ca_file, &self.cert_file, &self.key_file]
            .into_iter()
            .flatten()
            .map(PathBuf::as_path)
    }

    /// What the files look like now: changes when any is replaced or rewritten.
    fn stamp(&self) -> Vec<Option<(SystemTime, u64)>> {
        self.files()
            .map(|p| {
                std::fs::metadata(p)
                    .ok()
                    .and_then(|m| Some((m.modified().ok()?, m.len())))
            })
            .collect()
    }

    /// Reads the files into a client config.
    fn load(&self) -> Result<ClientConfig, String> {
        let mut roots = RootCertStore::empty();
        match &self.ca_file {
            Some(path) => {
                for cert in read_certs(path)? {
                    roots.add(cert).map_err(|e| format!("{}: {e}", path.display()))?;
                }
            }
            None => {
                let found = rustls_native_certs::load_native_certs();
                roots.add_parsable_certificates(found.certs);
                if roots.is_empty() {
                    return Err(format!(
                        "no trusted certificates found in the operating system ({} errors); set ca_file",
                        found.errors.len()
                    ));
                }
            }
        }
        let builder = ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots);
        match (&self.cert_file, &self.key_file) {
            (Some(cert), Some(key)) => {
                let key = PrivateKeyDer::from_pem_file(key).map_err(|e| format!("{}: {e}", key.display()))?;
                builder
                    .with_client_auth_cert(read_certs(cert)?, key)
                    .map_err(|e| format!("client certificate: {e}"))
            }
            (None, None) => Ok(builder.with_no_client_auth()),
            _ => Err("cert_file and key_file must be set together".into()),
        }
    }
}

/// The *ring* crypto provider. rustls 0.23.48 deprecates it because it has no post-quantum
/// key exchange; it is kept because aws-lc-rs, the alternative, needs a C toolchain and
/// slows every build, and Postgres servers rarely offer post-quantum key exchange yet.
#[allow(deprecated, reason = "see above")]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn read_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    let certs = CertificateDer::pem_file_iter(path)
        .and_then(|it| it.collect::<Result<Vec<_>, _>>())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if certs.is_empty() {
        return Err(format!("{}: no certificates", path.display()));
    }
    Ok(certs)
}

/// Makes the TLS side of each connection. Without TLS settings it is never used for a
/// handshake (connections are opened with `sslmode=disable`), but tokio-postgres still asks
/// for one per connection.
#[derive(Clone)]
pub(crate) struct Connector {
    tls: Option<Tls>,
    state: Arc<Mutex<State>>,
}

struct State {
    stamp: Vec<Option<(SystemTime, u64)>>,
    make: MakeRustlsConnect,
}

impl Connector {
    /// Reads the files once now, so bad settings fail at startup.
    pub(crate) fn new(tls: Option<Tls>) -> Result<Self, String> {
        let (stamp, config) = match &tls {
            Some(t) => (t.stamp(), t.load()?),
            None => (
                Vec::new(),
                ClientConfig::builder_with_provider(provider())
                    .with_safe_default_protocol_versions()
                    .map_err(|e| e.to_string())?
                    .with_root_certificates(RootCertStore::empty())
                    .with_no_client_auth(),
            ),
        };
        Ok(Self {
            tls,
            state: Arc::new(Mutex::new(State {
                stamp,
                make: MakeRustlsConnect::new(config),
            })),
        })
    }

    /// The connector for a new connection, after reading changed files.
    fn current(&self) -> MakeRustlsConnect {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tls) = &self.tls {
            let stamp = tls.stamp();
            if stamp != st.stamp {
                // On failure keep the last good config, and leave the stamp so the next
                // connection tries again.
                if let Ok(config) = tls.load() {
                    st.make = MakeRustlsConnect::new(config);
                    st.stamp = stamp;
                }
            }
        }
        st.make.clone()
    }
}

impl<S> MakeTlsConnect<S> for Connector
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = <MakeRustlsConnect as MakeTlsConnect<S>>::Stream;
    type TlsConnect = <MakeRustlsConnect as MakeTlsConnect<S>>::TlsConnect;
    type Error = <MakeRustlsConnect as MakeTlsConnect<S>>::Error;

    fn make_tls_connect(&mut self, domain: &str) -> Result<Self::TlsConnect, Self::Error> {
        MakeTlsConnect::<S>::make_tls_connect(&mut self.current(), domain)
    }
}
