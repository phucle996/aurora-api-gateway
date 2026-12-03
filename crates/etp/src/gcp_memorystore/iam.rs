use std::fmt;
use std::io::BufReader;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde_json::json;
use tokio::sync::Mutex;

use crate::config::split_host_port;
use crate::error::EtpError;
use crate::gcp_memorystore::config::{DEFAULT_GCP_SCOPE, GcpIamAuthSource};
use crate::tls::CompiledTlsConfig;
use crate::transport::{ColdConnectBlueprint, EtpStream};

#[derive(Clone, Debug)]
struct CachedGcpToken {
    token: String,
    expires_at_unix: u64,
}

enum ResolvedGcpSource {
    Metadata {
        host_header: String,
        path: String,
        blueprint: ColdConnectBlueprint,
    },
    ServiceAccount {
        client_email: String,
        token_uri: String,
        host_header: String,
        path: String,
        key_pair: Arc<RsaKeyPair>,
        rng: SystemRandom,
        blueprint: ColdConnectBlueprint,
    },
}

pub struct GcpTokenProvider {
    id: String,
    pub(crate) username: String,
    timeout: Duration,
    source: ResolvedGcpSource,
    cache: Mutex<Option<CachedGcpToken>>,
}

impl fmt::Debug for GcpTokenProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GcpTokenProvider")
            .field("id", &self.id)
            .field("username", &self.username)
            .finish()
    }
}

impl GcpTokenProvider {
    pub fn new(
        id: &str,
        username: String,
        auth_source: &GcpIamAuthSource,
        tls_override: Option<&CompiledTlsConfig>,
        timeout: Duration,
    ) -> Result<Self, EtpError> {
        let source = match auth_source {
            GcpIamAuthSource::MetadataEndpoint { endpoint } => {
                let (host, port, path, use_tls) = parse_http_url(id, endpoint)?;
                let tls_target = if use_tls {
                    if let Some(c) = tls_override {
                        Some(crate::tls::build_tls_target_for_host(id, &host, c)?)
                    } else {
                        let def = crate::tls::compile_tls_config(
                            id,
                            &host,
                            Some(&crate::config::EtpTlsConfig::default()),
                            &[],
                        )?;
                        def.as_ref()
                            .map(|c| crate::tls::build_tls_target_for_host(id, &host, c))
                            .transpose()?
                    }
                } else {
                    None
                };
                let blueprint = ColdConnectBlueprint::new(id, &host, port, tls_target, timeout);
                ResolvedGcpSource::Metadata {
                    host_header: format_http_host_header(&host, port, use_tls),
                    path,
                    blueprint,
                }
            }
            GcpIamAuthSource::ServiceAccount {
                client_email,
                private_key_pem,
                token_uri,
            } => {
                let mut reader = BufReader::new(private_key_pem.as_bytes());
                let key_der = rustls_pemfile::private_key(&mut reader)
                    .map_err(|e| {
                        EtpError::Config(format!(
                            "GcpMemorystore ETP '{id}' invalid Service Account PEM: {e}"
                        ))
                    })?
                    .ok_or_else(|| {
                        EtpError::Config(format!(
                            "GcpMemorystore ETP '{id}' private_key_pem contains no RSA private key"
                        ))
                    })?;
                let key_pair = RsaKeyPair::from_pkcs8(key_der.secret_der()).map_err(|e| {
                    EtpError::Config(format!(
                        "GcpMemorystore ETP '{id}' failed to parse PKCS8 RSA private key: {e}"
                    ))
                })?;
                let (host, port, path, use_tls) = parse_http_url(id, token_uri)?;
                let tls_target = if use_tls {
                    if let Some(c) = tls_override {
                        Some(crate::tls::build_tls_target_for_host(id, &host, c)?)
                    } else {
                        let def = crate::tls::compile_tls_config(
                            id,
                            &host,
                            Some(&crate::config::EtpTlsConfig::default()),
                            &[],
                        )?;
                        def.as_ref()
                            .map(|c| crate::tls::build_tls_target_for_host(id, &host, c))
                            .transpose()?
                    }
                } else {
                    None
                };
                let blueprint = ColdConnectBlueprint::new(id, &host, port, tls_target, timeout);
                ResolvedGcpSource::ServiceAccount {
                    client_email: client_email.clone(),
                    token_uri: token_uri.clone(),
                    host_header: format_http_host_header(&host, port, use_tls),
                    path,
                    key_pair: Arc::new(key_pair),
                    rng: SystemRandom::new(),
                    blueprint,
                }
            }
        };

        Ok(Self {
            id: id.to_string(),
            username,
            timeout,
            source,
            cache: Mutex::new(None),
        })
    }

    pub async fn get_token(&self) -> Result<String, EtpError> {
        let now = aurora_engine::clock::coarse_sec();
        let mut guard = self.cache.lock().await;
        if let Some(ref cached) = *guard
            && cached.expires_at_unix > now.saturating_add(30)
        {
            return Ok(cached.token.clone());
        }

        let fresh = self.fetch_fresh_token(now).await?;
        let token = fresh.token.clone();
        *guard = Some(fresh);
        Ok(token)
    }

    async fn fetch_fresh_token(&self, now: u64) -> Result<CachedGcpToken, EtpError> {
        let (mut stream, req_bytes) = match &self.source {
            ResolvedGcpSource::Metadata {
                host_header,
                path,
                blueprint,
            } => {
                let s = blueprint.connect_stream().await?;
                let req = format!(
                    "GET {path} HTTP/1.1\r\nHost: {host_header}\r\nMetadata-Flavor: Google\r\nConnection: close\r\n\r\n"
                );
                (s, req.into_bytes())
            }
            ResolvedGcpSource::ServiceAccount {
                client_email,
                token_uri,
                host_header,
                path,
                key_pair,
                rng,
                blueprint,
            } => {
                let jwt = sign_rs256_jwt(client_email, token_uri, now, key_pair, rng, &self.id)?;
                let body = format!(
                    "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={jwt}"
                );
                let s = blueprint.connect_stream().await?;
                let req = format!(
                    "POST {path} HTTP/1.1\r\nHost: {host_header}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                (s, req.into_bytes())
            }
        };

        let timeout_ms = u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX);
        let body_bytes = tokio::time::timeout(self.timeout, async move {
            stream.write_all(&req_bytes).await?;
            stream.flush().await?;
            read_http_response_body(&mut stream).await
        })
        .await
        .map_err(|_| EtpError::Timeout {
            id: self.id.clone(),
            timeout_ms,
        })??;

        let parsed: serde_json::Value = serde_json::from_slice(&body_bytes).map_err(|e| {
            EtpError::Config(format!(
                "GcpMemorystore '{}' IAM token JSON parse failed: {e}",
                self.id
            ))
        })?;
        let token = parsed
            .get("access_token")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                EtpError::Config(format!(
                    "GcpMemorystore '{}' IAM token response missing 'access_token': {parsed}",
                    self.id
                ))
            })?
            .to_string();
        let expires_in = parsed
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(3600)
            .max(60);
        Ok(CachedGcpToken {
            token,
            expires_at_unix: now.saturating_add(expires_in),
        })
    }
}

fn sign_rs256_jwt(
    client_email: &str,
    token_uri: &str,
    now_unix: u64,
    key_pair: &RsaKeyPair,
    rng: &SystemRandom,
    id: &str,
) -> Result<String, EtpError> {
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#.as_bytes());
    let claims = json!({
        "iss": client_email,
        "scope": DEFAULT_GCP_SCOPE,
        "aud": token_uri,
        "iat": now_unix,
        "exp": now_unix + 3600,
    })
    .to_string();
    let payload = URL_SAFE_NO_PAD.encode(claims.as_bytes());
    let signing_input = format!("{header}.{payload}");
    let mut sig = vec![0u8; key_pair.public().modulus_len()];
    key_pair
        .sign(&RSA_PKCS1_SHA256, rng, signing_input.as_bytes(), &mut sig)
        .map_err(|_| {
            EtpError::Config(format!(
                "GcpMemorystore '{id}' RS256 JWT signature generation failed"
            ))
        })?;
    let sig_b64 = URL_SAFE_NO_PAD.encode(&sig);
    Ok(format!("{signing_input}.{sig_b64}"))
}

fn parse_http_url(id: &str, raw: &str) -> Result<(String, u16, String, bool), EtpError> {
    let trimmed = raw.trim();
    let (use_tls, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(EtpError::Config(format!(
            "GcpMemorystore '{id}' token URL '{trimmed}' must start with http:// or https://"
        )));
    };
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let default_port = if use_tls { 443 } else { 80 };
    let (host, port) = split_host_port(authority, default_port, id)?;
    Ok((host, port, path, use_tls))
}

fn format_http_host_header(host: &str, port: u16, use_tls: bool) -> String {
    let default_port = if use_tls { 443 } else { 80 };
    let formatted_host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    if port == default_port {
        formatted_host
    } else {
        format!("{formatted_host}:{port}")
    }
}

async fn read_http_response_body(stream: &mut EtpStream) -> Result<Vec<u8>, EtpError> {
    let mut raw = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&tmp[..n]);
        if raw.len() > 256 * 1024 {
            return Err(EtpError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "GCP IAM HTTP response exceeded 256 KiB",
            )));
        }
    }
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(EtpError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "GCP IAM HTTP response missing header terminator",
        )));
    };
    let head = String::from_utf8_lossy(&raw[..split]);
    let status_ok = head
        .lines()
        .next()
        .is_some_and(|l| l.contains(" 200 ") || l.contains(" 201 "));
    let body = &raw[split + 4..];
    if !status_ok {
        return Err(EtpError::Config(format!(
            "GCP IAM token endpoint rejected request ({}) body={}",
            head.lines().next().unwrap_or(""),
            String::from_utf8_lossy(body)
        )));
    }
    Ok(body.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_http_url_variants() {
        let (h, p, path, tls) =
            parse_http_url("gcp-test", "http://127.0.0.1:8085/computeMetadata/token").unwrap();
        assert_eq!(h, "127.0.0.1");
        assert_eq!(p, 8085);
        assert_eq!(path, "/computeMetadata/token");
        assert!(!tls);

        let (h2, p2, path2, tls2) =
            parse_http_url("gcp-test", "https://oauth2.googleapis.com/token").unwrap();
        assert_eq!(h2, "oauth2.googleapis.com");
        assert_eq!(p2, 443);
        assert_eq!(path2, "/token");
        assert!(tls2);
    }

    #[test]
    fn test_format_http_host_header_port_elision() {
        assert_eq!(
            format_http_host_header("oauth2.googleapis.com", 443, true),
            "oauth2.googleapis.com"
        );
        assert_eq!(
            format_http_host_header("127.0.0.1", 8085, false),
            "127.0.0.1:8085"
        );
    }
}
