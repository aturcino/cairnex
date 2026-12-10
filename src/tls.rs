//! TLS for the HTTP and gRPC listeners (SPEC-005 §13-§18). Server side only:
//! this crate never makes an outbound connection.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use tokio_rustls::TlsAcceptor;

/// Which listener a connection arrived on; decides the ALPN protocol.
#[derive(Clone, Copy)]
pub enum Proto {
    Http,
    Grpc,
}

/// The certificate pair, re-readable without a restart (SPEC-005 §16).
pub struct TlsStore {
    cert: PathBuf,
    key: PathBuf,
    http: RwLock<Arc<ServerConfig>>,
    grpc: RwLock<Arc<ServerConfig>>,
}

/// TLS 1.3 preferred, 1.2 the floor. The ring provider only offers AEAD
/// suites with forward secrecy, so there is no weak suite to turn off.
// The ring provider is deprecated in favor of a post-quantum default that
// needs aws-lc-rs; ring keeps the binary small (SPEC-000 C3, SPEC-005 notes).
#[allow(deprecated)]
fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

fn build(cert: &Path, key: &Path, alpn: &[u8]) -> Result<Arc<ServerConfig>, String> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert)
        .map_err(|e| format!("cannot read certificate {}: {e}", cert.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("invalid certificate in {}: {e}", cert.display()))?;
    if certs.is_empty() {
        return Err(format!("no certificate found in {}", cert.display()));
    }
    let key = PrivateKeyDer::from_pem_file(key)
        .map_err(|e| format!("cannot read private key {}: {e}", key.display()))?;
    let mut cfg = ServerConfig::builder_with_provider(Arc::new(provider()))
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| format!("TLS setup failed: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("certificate and key do not work together: {e}"))?;
    cfg.alpn_protocols = vec![alpn.to_vec()];
    Ok(Arc::new(cfg))
}

impl TlsStore {
    pub fn load(cert: &Path, key: &Path) -> Result<Arc<Self>, String> {
        Ok(Arc::new(TlsStore {
            cert: cert.to_path_buf(),
            key: key.to_path_buf(),
            http: RwLock::new(build(cert, key, b"http/1.1")?),
            grpc: RwLock::new(build(cert, key, b"h2")?),
        }))
    }

    /// Re-read both files. On error the old certificate stays in use.
    pub fn reload(&self) -> Result<(), String> {
        let http = build(&self.cert, &self.key, b"http/1.1")?;
        let grpc = build(&self.cert, &self.key, b"h2")?;
        *self.http.write().unwrap_or_else(|e| e.into_inner()) = http;
        *self.grpc.write().unwrap_or_else(|e| e.into_inner()) = grpc;
        Ok(())
    }

    pub fn acceptor(&self, proto: Proto) -> TlsAcceptor {
        let lock = match proto {
            Proto::Http => &self.http,
            Proto::Grpc => &self.grpc,
        };
        TlsAcceptor::from(lock.read().unwrap_or_else(|e| e.into_inner()).clone())
    }
}

/// `cairnex tls self-signed`: a certificate for local use only (§18).
pub fn self_signed(out: &Path) -> Result<String, String> {
    let names = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ];
    let ck = rcgen::generate_simple_self_signed(names)
        .map_err(|e| format!("cannot generate a certificate: {e}"))?;
    std::fs::create_dir_all(out).map_err(|e| format!("cannot create {}: {e}", out.display()))?;
    let (cert, key) = (out.join("cert.pem"), out.join("key.pem"));
    std::fs::write(&cert, ck.cert.pem())
        .map_err(|e| format!("cannot write {}: {e}", cert.display()))?;
    write_private(&key, ck.signing_key.serialize_pem().as_bytes())?;
    Ok(format!(
        "wrote {} and {}\n\
         This certificate is self-signed for localhost and is NOT for production.\n\
         Use it with: cairnex --tls-cert {} --tls-key {}",
        cert.display(),
        key.display(),
        cert.display(),
        key.display()
    ))
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .and_then(|mut f| f.write_all(bytes))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_signed_loads_and_mismatches_are_rejected() {
        let base = std::env::temp_dir().join(format!("cairnex-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (a, b) = (base.join("a"), base.join("b"));
        let msg = self_signed(&a).unwrap();
        assert!(msg.contains("NOT for production"));
        self_signed(&b).unwrap();
        let store = TlsStore::load(&a.join("cert.pem"), &a.join("key.pem")).unwrap();
        store.reload().unwrap();
        assert!(TlsStore::load(&a.join("cert.pem"), &b.join("key.pem")).is_err());
        assert!(TlsStore::load(&a.join("missing.pem"), &a.join("key.pem")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}
