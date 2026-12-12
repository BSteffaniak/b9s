//! TLS for an API server: the CA from the kubeconfig (else the platform verifier), client
//! certificates, `tls-server-name`, and `insecure-skip-tls-verify`.

use std::sync::Arc;

use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::{
        ResolvesClientCert, WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::CryptoProvider,
    pki_types::{
        CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer,
        ServerName, UnixTime,
    },
    sign::CertifiedKey,
};

/// Why a TLS configuration could not be built.
#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    /// A PEM file could not be read.
    #[error("reading {path}: {source}")]
    Io {
        /// The file.
        path: std::path::PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// A `*-data` field is not valid base64.
    #[error("{field} is not valid base64: {source}")]
    Base64 {
        /// The kubeconfig field.
        field: &'static str,
        /// The cause.
        source: b9s_kube_models::base64::DecodeError,
    },
    /// No certificate in what should be a PEM certificate bundle.
    #[error("no PEM certificate found in {0}")]
    NoCertificate(&'static str),
    /// No private key in what should be a PEM key.
    #[error("no PEM private key found in {0}")]
    NoPrivateKey(&'static str),
    /// A client certificate without a key, or the reverse.
    #[error("client certificate and key must be given together")]
    IncompleteIdentity,
    /// `tls-server-name` is not a DNS name or IP address.
    #[error("invalid tls-server-name `{0}`")]
    InvalidServerName(String),
    /// rustls refused the configuration (bad CA, unsupported key, ...).
    #[error("tls: {0}")]
    Rustls(#[from] rustls::Error),
    /// The platform verifier could not be set up.
    #[error("platform TLS: {0}")]
    Platform(String),
}

/// A client certificate and its key, PEM-encoded.
#[derive(Clone, PartialEq, Eq)]
pub struct Identity {
    /// The certificate chain.
    pub cert_pem: Vec<u8>,
    /// The private key (PKCS#8, PKCS#1 or SEC1).
    pub key_pem: Vec<u8>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity").finish_non_exhaustive()
    }
}

/// What the TLS configuration is built from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TlsSettings {
    /// A PEM CA bundle; the platform verifier is used without one.
    pub ca_pem: Option<Vec<u8>>,
    /// Accept any server certificate.
    pub insecure: bool,
    /// Verify the server certificate against this name instead of the URL host.
    pub server_name: Option<String>,
    /// A client certificate.
    pub identity: Option<Identity>,
}

/// One PEM block: its label (`CERTIFICATE`) and decoded contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PemBlock {
    /// The label between `BEGIN ` and the dashes.
    pub label: String,
    /// The DER bytes.
    pub der: Vec<u8>,
}

/// Every PEM block in `input`; text outside blocks and undecodable blocks are skipped.
#[must_use]
pub fn parse_pem(input: &[u8]) -> Vec<PemBlock> {
    let text = String::from_utf8_lossy(input);
    let mut blocks = Vec::new();
    let mut current: Option<(String, String)> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(label) = line
            .strip_prefix("-----BEGIN ")
            .and_then(|l| l.strip_suffix("-----"))
        {
            current = Some((label.to_owned(), String::new()));
        } else if let Some(label) = line
            .strip_prefix("-----END ")
            .and_then(|l| l.strip_suffix("-----"))
        {
            if let Some((begin, body)) = current.take()
                && begin == label
                && let Ok(der) = b9s_kube_models::base64::decode(&body)
            {
                blocks.push(PemBlock { label: begin, der });
            }
        } else if let Some((_, body)) = &mut current
            && !line.contains(':')
        {
            // Lines with a colon are RFC 1421 headers (`Proc-Type: ...`), not data.
            body.push_str(line);
        }
    }
    blocks
}

fn certificates(pem: &[u8], what: &'static str) -> Result<Vec<CertificateDer<'static>>, TlsError> {
    let certs: Vec<_> = parse_pem(pem)
        .into_iter()
        .filter(|b| b.label == "CERTIFICATE")
        .map(|b| CertificateDer::from(b.der))
        .collect();
    if certs.is_empty() {
        return Err(TlsError::NoCertificate(what));
    }
    Ok(certs)
}

fn private_key(pem: &[u8]) -> Result<PrivateKeyDer<'static>, TlsError> {
    parse_pem(pem)
        .into_iter()
        .find_map(|b| match b.label.as_str() {
            "PRIVATE KEY" => Some(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(b.der))),
            "RSA PRIVATE KEY" => Some(PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(b.der))),
            "EC PRIVATE KEY" => Some(PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(b.der))),
            _ => None,
        })
        .ok_or(TlsError::NoPrivateKey("client key"))
}

/// The crypto provider: the process default, else ring (as `switchy_http` does).
#[must_use]
// ring matches switchy_http's own fallback; switch together with switchy.
#[allow(deprecated)]
pub fn provider() -> Arc<CryptoProvider> {
    CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()))
}

/// Build a rustls client configuration.
///
/// # Errors
///
/// * [`TlsError`] for an unusable CA, client certificate, key or server name
pub fn client_config(settings: &TlsSettings) -> Result<rustls::ClientConfig, TlsError> {
    let provider = provider();
    let mut config = if settings.insecure {
        verifier_config(&provider, Arc::new(AcceptAnyServer(Arc::clone(&provider))))?
    } else if let Some(ca) = &settings.ca_pem {
        let mut roots = rustls::RootCertStore::empty();
        for cert in certificates(ca, "certificate authority")? {
            roots.add(cert)?;
        }
        let webpki: Arc<dyn ServerCertVerifier> =
            WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
                .build()
                .map_err(|e| TlsError::Platform(e.to_string()))?;
        let verifier = match &settings.server_name {
            Some(name) => Arc::new(NameOverride::new(webpki, name)?),
            None => webpki,
        };
        verifier_config(&provider, verifier)?
    } else {
        if let Some(name) = &settings.server_name {
            // switchy_http's platform config does not expose its verifier for wrapping.
            log::warn!(
                "tls-server-name `{name}` is ignored without certificate-authority data; \
                 the platform verifier checks the URL host"
            );
        }
        switchy_http::native::platform_tls().map_err(|e| TlsError::Platform(e.to_string()))?
    };
    if let Some(identity) = &settings.identity {
        let certs = certificates(&identity.cert_pem, "client certificate")?;
        let key = provider
            .key_provider
            .load_private_key(private_key(&identity.key_pem)?)?;
        config.client_auth_cert_resolver =
            Arc::new(StaticIdentity(Arc::new(CertifiedKey::new(certs, key))));
    }
    Ok(config)
}

fn verifier_config(
    provider: &Arc<CryptoProvider>,
    verifier: Arc<dyn ServerCertVerifier>,
) -> Result<rustls::ClientConfig, TlsError> {
    Ok(
        rustls::ClientConfig::builder_with_provider(Arc::clone(provider))
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth(),
    )
}

#[derive(Debug)]
struct StaticIdentity(Arc<CertifiedKey>);

impl ResolvesClientCert for StaticIdentity {
    fn resolve(
        &self,
        _root_hint_subjects: &[&[u8]],
        _sigschemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0))
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// Verifies certificates against a fixed name instead of the dialed host.
#[derive(Debug)]
struct NameOverride {
    inner: Arc<dyn ServerCertVerifier>,
    name: ServerName<'static>,
}

impl NameOverride {
    fn new(inner: Arc<dyn ServerCertVerifier>, name: &str) -> Result<Self, TlsError> {
        let name = ServerName::try_from(name.to_owned())
            .map_err(|_| TlsError::InvalidServerName(name.to_owned()))?;
        Ok(Self { inner, name })
    }
}

impl ServerCertVerifier for NameOverride {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.inner
            .verify_server_cert(end_entity, intermediates, &self.name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// `insecure-skip-tls-verify`: any certificate is accepted (handshake signatures are still
/// checked, so the peer must hold the key of the certificate it sent).
#[derive(Debug)]
struct AcceptAnyServer(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAnyServer {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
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
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multiple_pem_blocks() {
        let pem =
            b"junk before\n-----BEGIN CERTIFICATE-----\nZm9v\nYmFy\n-----END CERTIFICATE-----\n\
-----BEGIN CERTIFICATE-----\r\nYmF6\r\n-----END CERTIFICATE-----\r\n\
-----BEGIN EC PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nYQ==\n-----END EC PRIVATE KEY-----\n\
-----BEGIN CERTIFICATE-----\nYQ==\n-----END MISMATCH-----\n";
        let blocks = parse_pem(pem);
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].der, b"foobar");
        assert_eq!(blocks[1].der, b"baz");
        assert_eq!(blocks[2].label, "EC PRIVATE KEY");
        assert_eq!(blocks[2].der, b"a");
    }

    #[test]
    fn missing_material_is_reported() {
        assert!(matches!(
            certificates(b"nothing", "certificate authority"),
            Err(TlsError::NoCertificate(_))
        ));
        assert!(matches!(
            private_key(b"-----BEGIN CERTIFICATE-----\nYQ==\n-----END CERTIFICATE-----"),
            Err(TlsError::NoPrivateKey(_))
        ));
        let settings = TlsSettings {
            ca_pem: Some(b"not pem".to_vec()),
            ..TlsSettings::default()
        };
        assert!(matches!(
            client_config(&settings),
            Err(TlsError::NoCertificate(_))
        ));
    }

    #[test]
    fn insecure_config_builds() {
        let settings = TlsSettings {
            insecure: true,
            ..TlsSettings::default()
        };
        client_config(&settings).unwrap();
    }
}
