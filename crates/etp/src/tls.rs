//! Shared hardware-accelerated TLS precompiler and runtime connector builder (`aurora-etp::tls`).
//!
//! Strictly loads trust material from `EtpTlsConfig` / [`CompiledTlsConfig`]
//! (`ca_cert_pem` / `pinned_cert_sha256` / `client_cert_pem` + `client_key_pem`,
//! falling back only to static `webpki_roots`); OS certificate stores are never accessed.
//!
//! ```text
//!   control-worker: compile_tls_config(&EtpTlsConfig)
//!     ├─ parse PEM certs & private key (PKCS8/PKCS1/SEC1) -> raw DER bytes
//!     ├─ parse SHA-256 pin hex                            -> [u64; 4] LE words
//!     ├─ resolve & validate canonical SNI + ALPN bytes
//!     └─ dry-run ClientConfig validation                  -> CompiledTlsConfig
//!                                                                  │
//!   dataplane runtime: build_tls_target(&CompiledTlsConfig) ◄──────┘
//!     ├─ O(1) OnceLock<Arc<CryptoProvider>> (aws-lc-rs: AES-GCM on HW AES+PCLMULQDQ/NEON-AES, ChaCha20 fallback)
//!     ├─ O(1) OnceLock<Arc<RootCertStore>>  (webpki_roots fallback; never touches OS cert stores)
//!     ├─ PinnedSha256ServerCertVerifier     (aws_lc_rs SHA256 SHA-NI/AVX2/ARMv8-CE + constant-time LE word compare)
//!     └─ prebuilt TlsConnector + ServerName -> Stored directly in ColdConnectBlueprint
//! ```

use std::fmt;
use std::io::BufReader;
use std::sync::{Arc, OnceLock};

use aws_lc_rs::digest::{SHA256, digest};
use rustls::ClientConfig;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer,
    ServerName, UnixTime,
};
use rustls::RootCertStore;
use serde::{Deserialize, Serialize};
use tokio_rustls::TlsConnector;

use crate::config::{EtpTlsConfig, EtpTlsVersion};
use crate::error::EtpError;

static SHARED_CRYPTO_PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
static SHARED_WEBPKI_ROOTS: OnceLock<Arc<RootCertStore>> = OnceLock::new();

#[inline]
fn shared_crypto_provider() -> Arc<CryptoProvider> {
    Arc::clone(SHARED_CRYPTO_PROVIDER.get_or_init(|| {
        let mut provider = rustls::crypto::aws_lc_rs::default_provider();

        // Decoupled compile-time hardware feature check: prefer AES-GCM only when hardware AES +
        // carry-less multiplication (x86_64) or ARMv8 Crypto Extensions (aarch64) are enabled.
        #[cfg(any(
            all(
                target_arch = "x86_64",
                target_feature = "aes",
                target_feature = "pclmulqdq"
            ),
            all(target_arch = "aarch64", target_feature = "aes")
        ))]
        let has_hw_aes = true;

        #[cfg(not(any(
            all(
                target_arch = "x86_64",
                target_feature = "aes",
                target_feature = "pclmulqdq"
            ),
            all(target_arch = "aarch64", target_feature = "aes")
        )))]
        let has_hw_aes = false;

        if !has_hw_aes {
            // Promote ChaCha20-Poly1305 ahead of AES-GCM on baseline CPUs without HW AES.
            provider.cipher_suites.sort_by_key(|suite| {
                let name = format!("{:?}", suite.suite());
                if name.contains("CHACHA20") { 0 } else { 1 }
            });
        }

        Arc::new(provider)
    }))
}

#[inline]
fn shared_webpki_roots() -> Arc<RootCertStore> {
    Arc::clone(SHARED_WEBPKI_ROOTS.get_or_init(|| {
        let mut store = RootCertStore::empty();
        store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Arc::new(store)
    }))
}

/// Private key ASN.1 framing kind detected during control-worker PEM compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum CompiledPrivateKeyKind {
    Pkcs8 = 0,
    Pkcs1 = 1,
    Sec1 = 2,
}

impl CompiledPrivateKeyKind {
    /// Parses a raw byte tag into [`CompiledPrivateKeyKind`].
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Pkcs8),
            1 => Some(Self::Pkcs1),
            2 => Some(Self::Sec1),
            _ => None,
        }
    }
}

/// Pre-validated TLS server certificate verification policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompiledTlsVerifyMode {
    WebPkiDefaults,
    CustomCaDer(Vec<Vec<u8>>),
    PinnedSha256([u64; 4]),
    InsecureSkipVerify,
}

/// Binary-ready precompiled TLS configuration produced at `control-worker` compile time.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledTlsConfig {
    pub server_name: String,
    pub server_name_is_override: bool,
    pub tls_version: EtpTlsVersion,
    pub verify_mode: CompiledTlsVerifyMode,
    pub client_certs_der: Vec<Vec<u8>>,
    pub client_key: Option<(CompiledPrivateKeyKind, Vec<u8>)>,
    pub alpn_protocols: Vec<Vec<u8>>,
}

impl fmt::Debug for CompiledTlsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompiledTlsConfig")
            .field("server_name", &self.server_name)
            .field("server_name_is_override", &self.server_name_is_override)
            .field("tls_version", &self.tls_version)
            .field("verify_mode", &self.verify_mode)
            .field("client_certs_count", &self.client_certs_der.len())
            .field("has_client_key", &self.client_key.is_some())
            .field("alpn_protocols", &self.alpn_protocols)
            .finish()
    }
}

/// Pre-wired runtime TLS connector & SNI stored directly in each provider's `ColdConnectBlueprint`.
#[derive(Clone)]
pub struct CompiledTlsTarget {
    pub connector: TlsConnector,
    pub server_name: ServerName<'static>,
}

impl fmt::Debug for CompiledTlsTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompiledTlsTarget")
            .field("server_name", &self.server_name)
            .finish()
    }
}

#[derive(Debug, Clone, Copy)]
struct InsecureServerCertVerifier;

impl rustls::client::danger::ServerCertVerifier for InsecureServerCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        shared_crypto_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Debug, Clone, Copy)]
struct PinnedSha256ServerCertVerifier {
    pinned_words: [u64; 4],
}

impl rustls::client::danger::ServerCertVerifier for PinnedSha256ServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        // Hardware-accelerated SHA-256 via aws-lc-rs (SHA-NI/AVX2 on x86_64, ARMv8 Crypto on aarch64).
        let hashed = digest(&SHA256, end_entity.as_ref());
        let bytes = hashed.as_ref();
        let actual = [
            u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
            u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
        ];
        let diff = (actual[0] ^ self.pinned_words[0])
            | (actual[1] ^ self.pinned_words[1])
            | (actual[2] ^ self.pinned_words[2])
            | (actual[3] ^ self.pinned_words[3]);
        if diff != 0 {
            return Err(rustls::Error::General(
                "Server certificate SHA-256 integer pin mismatch".to_string(),
            ));
        }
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
            &shared_crypto_provider().signature_verification_algorithms,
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
            &shared_crypto_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        shared_crypto_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn parse_certs_pem(pem: &str) -> Result<Vec<Vec<u8>>, EtpError> {
    let mut reader = BufReader::new(pem.as_bytes());
    let certs: Vec<Vec<u8>> = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| EtpError::Tls(format!("Failed to parse PEM certificates: {e}")))?
        .into_iter()
        .map(|c| c.to_vec())
        .collect();
    if certs.is_empty() {
        return Err(EtpError::Tls(
            "Certificate PEM contains no certificates".to_string(),
        ));
    }
    Ok(certs)
}

fn parse_private_key_pem(pem: &str) -> Result<(CompiledPrivateKeyKind, Vec<u8>), EtpError> {
    let mut reader = BufReader::new(pem.as_bytes());
    let key = rustls_pemfile::private_key(&mut reader)
        .map_err(|e| EtpError::Tls(format!("Failed to parse PEM private key: {e}")))?
        .ok_or_else(|| EtpError::Tls("Private key PEM contains no valid key".to_string()))?;
    match key {
        PrivateKeyDer::Pkcs8(k) => Ok((CompiledPrivateKeyKind::Pkcs8, k.secret_pkcs8_der().to_vec())),
        PrivateKeyDer::Pkcs1(k) => Ok((CompiledPrivateKeyKind::Pkcs1, k.secret_pkcs1_der().to_vec())),
        PrivateKeyDer::Sec1(k) => Ok((CompiledPrivateKeyKind::Sec1, k.secret_sec1_der().to_vec())),
        _ => Err(EtpError::Tls("Unsupported private key encoding".to_string())),
    }
}

fn private_key_from_parts(kind: CompiledPrivateKeyKind, bytes: &[u8]) -> PrivateKeyDer<'static> {
    match kind {
        CompiledPrivateKeyKind::Pkcs8 => {
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(bytes.to_vec()))
        }
        CompiledPrivateKeyKind::Pkcs1 => {
            PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(bytes.to_vec()))
        }
        CompiledPrivateKeyKind::Sec1 => PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(bytes.to_vec())),
    }
}

/// Compiles raw PEM/hex [`EtpTlsConfig`] into binary DER / integer [`CompiledTlsConfig`]
/// and dry-run validates that `rustls::ClientConfig` builds without error.
pub fn compile_tls_config(
    id: &str,
    host: &str,
    tls_opt: Option<&EtpTlsConfig>,
    alpn_protocols: &[&[u8]],
) -> Result<Option<CompiledTlsConfig>, EtpError> {
    let Some(tls_cfg) = tls_opt else {
        return Ok(None);
    };
    tls_cfg.validate()?;

    let explicit_sni = tls_cfg
        .server_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let server_name_is_override = explicit_sni.is_some();
    let server_name_raw = explicit_sni.unwrap_or(host);
    // Validate SNI syntax early at compile time.
    ServerName::try_from(server_name_raw.to_string()).map_err(|e| {
        EtpError::Tls(format!(
            "ETP '{id}' invalid TLS server name '{server_name_raw}': {e}"
        ))
    })?;

    let verify_mode = if tls_cfg.insecure_skip_verify {
        CompiledTlsVerifyMode::InsecureSkipVerify
    } else if let Some(pinned_words) = tls_cfg.parse_pinned_sha256_u64x4()? {
        CompiledTlsVerifyMode::PinnedSha256(pinned_words)
    } else if let Some(ca_pem) = &tls_cfg.ca_cert_pem {
        CompiledTlsVerifyMode::CustomCaDer(parse_certs_pem(ca_pem.trim())?)
    } else {
        CompiledTlsVerifyMode::WebPkiDefaults
    };

    let (client_certs_der, client_key) = match (&tls_cfg.client_cert_pem, &tls_cfg.client_key_pem) {
        (Some(cert_pem), Some(key_pem)) => {
            let certs = parse_certs_pem(cert_pem.trim())?;
            let key = parse_private_key_pem(key_pem.trim())?;
            (certs, Some(key))
        }
        (None, None) => (Vec::new(), None),
        (Some(_), None) => {
            return Err(EtpError::Tls(
                "client_cert_pem was provided without client_key_pem".to_string(),
            ));
        }
        (None, Some(_)) => {
            return Err(EtpError::Tls(
                "client_key_pem was provided without client_cert_pem".to_string(),
            ));
        }
    };

    let compiled = CompiledTlsConfig {
        server_name: server_name_raw.to_string(),
        server_name_is_override,
        tls_version: tls_cfg.tls_version,
        verify_mode,
        client_certs_der,
        client_key,
        alpn_protocols: alpn_protocols.iter().map(|p| p.to_vec()).collect(),
    };

    // Dry-run compile ClientConfig at control-worker compile time so invalid cert/key pairs fail early.
    let _ = build_tls_target(id, &compiled)?;
    Ok(Some(compiled))
}

/// Constructs a runtime [`CompiledTlsTarget`] (prebuilt `TlsConnector` + `ServerName`) directly
/// from precompiled DER/integer slices with zero PEM or hex parsing.
pub fn build_tls_target_from_slices<'a, I>(
    id: &str,
    server_name: &str,
    tls_version: EtpTlsVersion,
    verify_mode: CompiledTlsVerifyModeRef<'a>,
    client_certs_der: I,
    client_key: Option<(CompiledPrivateKeyKind, &'a [u8])>,
    alpn_protocols: &[&[u8]],
) -> Result<CompiledTlsTarget, EtpError>
where
    I: IntoIterator<Item = &'a [u8]>,
{
    let versions: &[&'static rustls::SupportedProtocolVersion] = match tls_version {
        EtpTlsVersion::Auto => &[&rustls::version::TLS13, &rustls::version::TLS12],
        EtpTlsVersion::Tls12 => &[&rustls::version::TLS12],
        EtpTlsVersion::Tls13 => &[&rustls::version::TLS13],
    };

    let builder = ClientConfig::builder_with_provider(shared_crypto_provider())
        .with_protocol_versions(versions)
        .map_err(|e| EtpError::Tls(format!("Failed to select TLS versions: {e}")))?;

    let builder = match verify_mode {
        CompiledTlsVerifyModeRef::InsecureSkipVerify => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(InsecureServerCertVerifier)),
        CompiledTlsVerifyModeRef::PinnedSha256(pinned_words) => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedSha256ServerCertVerifier {
                pinned_words,
            })),
        CompiledTlsVerifyModeRef::CustomCaDer(certs) => {
            let mut root_store = RootCertStore::empty();
            for der in certs {
                root_store
                    .add(CertificateDer::from(der.to_vec()))
                    .map_err(|e| EtpError::Tls(format!("Invalid CA certificate: {e}")))?;
            }
            builder.with_root_certificates(root_store)
        }
        CompiledTlsVerifyModeRef::WebPkiDefaults => {
            builder.with_root_certificates(shared_webpki_roots())
        }
    };

    let mut client_config = match client_key {
        Some((kind, key_bytes)) => {
            let certs: Vec<CertificateDer<'static>> = client_certs_der
                .into_iter()
                .map(|c| CertificateDer::from(c.to_vec()))
                .collect();
            if certs.is_empty() {
                return Err(EtpError::Tls(
                    "client_key was provided without client_certs_der".to_string(),
                ));
            }
            let key = private_key_from_parts(kind, key_bytes);
            builder
                .with_client_auth_cert(certs, key)
                .map_err(|e| EtpError::Tls(format!("Invalid client auth key/cert: {e}")))?
        }
        None => builder.with_no_client_auth(),
    };

    if !alpn_protocols.is_empty() {
        client_config.alpn_protocols = alpn_protocols.iter().map(|p| p.to_vec()).collect();
    }
    client_config.resumption = rustls::client::Resumption::in_memory_sessions(64);

    let parsed_server_name = ServerName::try_from(server_name.to_string()).map_err(|e| {
        EtpError::Tls(format!(
            "ETP '{id}' invalid TLS server name '{server_name}': {e}"
        ))
    })?;

    Ok(CompiledTlsTarget {
        connector: TlsConnector::from(Arc::new(client_config)),
        server_name: parsed_server_name,
    })
}

/// Zero-copy verification mode view used when building from SHM offset slices.
pub enum CompiledTlsVerifyModeRef<'a> {
    WebPkiDefaults,
    CustomCaDer(Vec<&'a [u8]>),
    PinnedSha256([u64; 4]),
    InsecureSkipVerify,
}

/// Constructs [`CompiledTlsTarget`] directly from an owned [`CompiledTlsConfig`].
pub fn build_tls_target(
    id: &str,
    compiled: &CompiledTlsConfig,
) -> Result<CompiledTlsTarget, EtpError> {
    build_tls_target_for_host(id, &compiled.server_name, compiled)
}

/// Constructs [`CompiledTlsTarget`] for a specific node/broker `host`, honoring
/// [`CompiledTlsConfig::server_name_is_override`] when explicit SNI was configured.
pub fn build_tls_target_for_host(
    id: &str,
    host: &str,
    compiled: &CompiledTlsConfig,
) -> Result<CompiledTlsTarget, EtpError> {
    let verify_ref = match &compiled.verify_mode {
        CompiledTlsVerifyMode::WebPkiDefaults => CompiledTlsVerifyModeRef::WebPkiDefaults,
        CompiledTlsVerifyMode::CustomCaDer(certs) => {
            CompiledTlsVerifyModeRef::CustomCaDer(certs.iter().map(Vec::as_slice).collect())
        }
        CompiledTlsVerifyMode::PinnedSha256(words) => {
            CompiledTlsVerifyModeRef::PinnedSha256(*words)
        }
        CompiledTlsVerifyMode::InsecureSkipVerify => CompiledTlsVerifyModeRef::InsecureSkipVerify,
    };
    let sni = if compiled.server_name_is_override {
        compiled.server_name.as_str()
    } else {
        host
    };
    let alpn_refs: Vec<&[u8]> = compiled.alpn_protocols.iter().map(Vec::as_slice).collect();
    build_tls_target_from_slices(
        id,
        sni,
        compiled.tls_version,
        verify_ref,
        compiled.client_certs_der.iter().map(Vec::as_slice),
        compiled
            .client_key
            .as_ref()
            .map(|(k, b)| (*k, b.as_slice())),
        &alpn_refs,
    )
}
