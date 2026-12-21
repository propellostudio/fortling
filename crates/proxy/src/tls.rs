//! TLS pieces: the per-sandbox CA, on-demand certificates for inspected hosts, and
//! the client configuration for upstream connections.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use crate::protocol::Ca;

/// The crypto provider for every TLS config here: *ring*. rustls deprecates it
/// because it lacks post-quantum key exchange; the alternative (aws-lc-rs) brings
/// OpenSSL-licensed code we have not cleared yet (DECISIONS D32). It only affects
/// hosts the proxy decrypts: tunnelled TLS stays end to end.
#[allow(deprecated)]
pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

pub fn install_crypto_provider() {
    let _ = provider().as_ref().clone().install_default();
}

/// Generate a CA for one sandbox. Only that sandbox trusts it.
pub fn generate_ca(common_name: &str) -> Result<Ca, String> {
    let key = KeyPair::generate().map_err(|e| e.to_string())?;
    let mut params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, common_name);
    dn.push(DnType::OrganizationName, "fortling sandbox");
    params.distinguished_name = dn;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    Ok(Ca {
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    })
}

/// Mints and caches a certificate per SNI host, signed by the sandbox CA.
pub struct Minter {
    issuer: Issuer<'static, KeyPair>,
    leaf_key: KeyPair,
    signing_key: Arc<dyn rustls::sign::SigningKey>,
    cache: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

impl std::fmt::Debug for Minter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Minter")
    }
}

impl Minter {
    pub fn new(ca: &Ca) -> Result<Self, String> {
        let ca_key = KeyPair::from_pem(&ca.key_pem).map_err(|e| format!("CA key: {e}"))?;
        let issuer =
            Issuer::from_ca_cert_pem(&ca.cert_pem, ca_key).map_err(|e| format!("CA cert: {e}"))?;
        let leaf_key = KeyPair::generate().map_err(|e| e.to_string())?;
        let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
        let signing_key =
            rustls::crypto::ring::sign::any_supported_type(&der).map_err(|e| e.to_string())?;
        Ok(Minter {
            issuer,
            leaf_key,
            signing_key,
            cache: Mutex::new(HashMap::new()),
        })
    }

    pub fn cert_for(&self, host: &str) -> Option<Arc<CertifiedKey>> {
        let host = crate::policy::normalize_host(host)?;
        let mut cache = self.cache.lock().unwrap();
        if let Some(c) = cache.get(&host) {
            return Some(c.clone());
        }
        let mut params = CertificateParams::new(vec![host.clone()]).ok()?;
        params
            .distinguished_name
            .push(DnType::CommonName, host.clone());
        params.use_authority_key_identifier_extension = true;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let cert = params.signed_by(&self.leaf_key, &self.issuer).ok()?;
        let ck = Arc::new(CertifiedKey::new(
            vec![cert.der().clone()],
            self.signing_key.clone(),
        ));
        cache.insert(host, ck.clone());
        Some(ck)
    }
}

impl ResolvesServerCert for Minter {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.cert_for(hello.server_name()?)
    }
}

/// Server side of an inspected connection. HTTP/1.1 only.
pub fn server_config(minter: Arc<Minter>) -> Arc<rustls::ServerConfig> {
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("ring supports the default versions")
        .with_no_client_auth()
        .with_cert_resolver(minter);
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(cfg)
}

/// Client side towards the real host: public roots (Mozilla's set), plus extra
/// roots in tests.
pub fn client_config(extra_roots_pem: Option<&str>) -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(pem) = extra_roots_pem {
        for c in pem_certs(pem)? {
            roots.add(c).map_err(|e| format!("extra root: {e}"))?;
        }
    }
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

pub fn pem_certs(pem: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    use rustls_pki_types::pem::PemObject;
    CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("PEM: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::client::danger::ServerCertVerifier;

    #[test]
    fn ca_signs_leaf_that_verifies() {
        install_crypto_provider();
        let ca = generate_ca("test CA").unwrap();
        let m = Minter::new(&ca).unwrap();
        let leaf = m.cert_for("API.example.com").unwrap();
        assert!(Arc::ptr_eq(&leaf, &m.cert_for("api.example.com").unwrap()));
        assert!(m.cert_for("1.2.3.4").is_none());

        let mut roots = rustls::RootCertStore::empty();
        for c in pem_certs(&ca.cert_pem).unwrap() {
            roots.add(c).unwrap();
        }
        let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            provider(),
        )
        .build()
        .unwrap();
        let name = rustls_pki_types::ServerName::try_from("api.example.com").unwrap();
        verifier
            .verify_server_cert(
                &leaf.cert[0],
                &[],
                &name,
                &[],
                rustls_pki_types::UnixTime::now(),
            )
            .expect("leaf verifies against the sandbox CA");
        let other = rustls_pki_types::ServerName::try_from("evil.com").unwrap();
        assert!(
            verifier
                .verify_server_cert(
                    &leaf.cert[0],
                    &[],
                    &other,
                    &[],
                    rustls_pki_types::UnixTime::now()
                )
                .is_err()
        );
    }
}
