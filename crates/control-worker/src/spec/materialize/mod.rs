pub mod l4;
pub mod route;
pub mod tls;
pub mod upstream;

#[cfg(test)]
mod tests;

pub use l4::generate_l4_streams_conf;
pub use route as routing;
pub use route::generate_domain_routing_conf;
pub use tls::materialize_tls;
pub use upstream::generate_upstreams_conf;

use super::schema::Spec;
use aurora_engine::BundleShmWriter;
use aurora_etp::shm::compile_etps_to_shm_with_dns;
use aurora_plugin::{compile_bundle_from_shm, pack_compiled_bundle_shm};
use sha2::{Digest, Sha256};
use std::path::Path;
use tracing::info;

pub struct MaterializeResult {
    pub nginx_changed: bool,
    pub shm_seq: u64,
}

/// Validates that an identifier or address rendered into NGINX config contains no control/delimiter injection.
pub(crate) fn validate_nginx_token(field: &str, val: &str) -> Result<(), String> {
    if val.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if val.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(c, ';' | '{' | '}' | '"' | '\'' | '\\' | '$')
    }) {
        return Err(format!("{field} contains forbidden NGINX token characters"));
    }
    Ok(())
}

/// Validates an NGINX location path pattern against directive breaks and braces.
pub(crate) fn validate_nginx_path(field: &str, val: &str) -> Result<(), String> {
    if val.trim().is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if val
        .chars()
        .any(|c| c.is_control() || matches!(c, ';' | '{' | '}'))
    {
        return Err(format!("{field} contains forbidden NGINX directive characters"));
    }
    Ok(())
}

/// Validates a file stem (`cert.id`, `location.upstream`) against path traversal and injection.
pub(crate) fn validate_path_component(field: &str, val: &str) -> Result<(), String> {
    validate_nginx_token(field, val)?;
    if val == "." || val == ".." || val.contains('/') || val.contains("..") {
        return Err(format!("{field} contains forbidden path traversal characters"));
    }
    Ok(())
}

/// Returns a collision-free content-addressed origin-TLS CA filename for `(upstream, ca_pem)`.
pub(crate) fn origin_tls_ca_filename(upstream: &str, ca_pem: &str) -> String {
    let mut h = Sha256::new();
    h.update(ca_pem.as_bytes());
    let digest = hex::encode(h.finalize());
    format!("{upstream}_{}_ca.crt", &digest[..12])
}

/// Returns collision-free `(client.crt, client.key)` filenames for `(upstream, cert_pem, key_pem)`.
pub(crate) fn origin_tls_client_filenames(
    upstream: &str,
    client_cert: &str,
    client_key: &str,
) -> (String, String) {
    let mut h = Sha256::new();
    h.update(client_cert.as_bytes());
    h.update(b"\0");
    h.update(client_key.as_bytes());
    let digest = hex::encode(h.finalize());
    let tag = &digest[..12];
    (
        format!("{upstream}_{tag}_client.crt"),
        format!("{upstream}_{tag}_client.key"),
    )
}

/// Validates every spec string interpolated into NGINX config or file paths before disk writes.
pub fn validate_spec_nginx_safety(spec: &Spec) -> Result<(), String> {
    for lis in &spec.listeners {
        validate_nginx_token("listener.id", lis.id.trim())?;
        if !lis.bind.trim().is_empty() {
            validate_nginx_token("listener.bind", lis.bind.trim())?;
        }
        if !lis.default_ssl_id.trim().is_empty() {
            validate_path_component("listener.default_ssl_id", lis.default_ssl_id.trim())?;
        }
    }
    for up in &spec.upstreams {
        validate_path_component("upstream.name", up.name.trim())?;
        for s in &up.servers {
            validate_nginx_token("upstream.server.addr", s.addr.trim())?;
            if let Some(ref ft) = s.fail_timeout
                && !ft.trim().is_empty()
            {
                validate_nginx_token("upstream.server.fail_timeout", ft.trim())?;
            }
        }
    }
    for cert in &spec.certificates {
        validate_path_component("certificate.id", cert.id.trim())?;
        if cert.mtls_enabled && cert.client_ca_pem.trim().is_empty() {
            return Err(format!(
                "certificate '{}' has mtls_enabled=true with empty client_ca_pem",
                cert.id
            ));
        }
    }
    for domain in &spec.routing.domains {
        let host = domain.host.trim();
        if !host.is_empty() {
            validate_nginx_token("domain.host", host)?;
        }
        for loc in &domain.locations {
            validate_nginx_path("location.path", &loc.path)?;
            let upstream = loc.upstream.trim();
            if !upstream.is_empty() {
                validate_path_component("location.upstream", upstream)?;
            }
            if let Some(tls) = &loc.origin_tls
                && tls.enabled
                && !tls.sni_host.trim().is_empty()
            {
                validate_nginx_token("location.origin_tls.sni_host", tls.sni_host.trim())?;
            }
        }
    }
    Ok(())
}

/// Compiles ETPs + plugin configs and validates the resulting binary SHM payload in memory.
pub async fn compile_validated_bundle_bytes(
    spec: &Spec,
) -> Result<(u64, Vec<u8>), Box<dyn std::error::Error + Send + Sync>> {
    let snapshot = spec
        .to_compiled_snapshot()
        .map_err(|e| format!("bundle validation failed: {e}"))?;
    let etp_shm = compile_etps_to_shm_with_dns(&snapshot.etps)
        .await
        .map_err(|e| format!("bundle validation failed: ETP SHM precompile failed: {e}"))?;
    let payload = pack_compiled_bundle_shm(&etp_shm, &snapshot)
        .map_err(|e| format!("bundle validation failed: SHM pack failed: {e}"))?;
    compile_bundle_from_shm(&payload, None)
        .map_err(|e| format!("bundle validation failed: {e}"))?;
    Ok((snapshot.generation, payload))
}

/// Publishes a previously validated binary bundle payload into A/B SHM.
pub fn publish_compiled_payload(
    shm_path: &Path,
    generation: u64,
    payload: &[u8],
) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
    if let Some(parent) = shm_path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent)?;
    }

    let path_str = shm_path
        .to_str()
        .ok_or("shm_path contains non-UTF-8 characters")?;
    let seq = BundleShmWriter::publish(path_str, generation, payload)
        .map_err(|e| format!("SHM A/B publish failed at {path_str}: {e:?}"))?;
    Ok(seq)
}

/// Precompiles ETPs (TLS DER + pins + seed DNS IPs) into a `#[repr(C)]` SHM ETP image,
/// packs the zero-JSON binary bundle, validates it, and publishes into A/B SHM.
pub async fn publish_bundle_to_shm(
    spec: &Spec,
    shm_path: &Path,
) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
    let (generation, payload) = compile_validated_bundle_bytes(spec).await?;
    publish_compiled_payload(shm_path, generation, &payload)
}

/// Atomically writes bytes to `dest` via a temporary file only if content changed.
pub async fn atomic_write_if_changed(dest: &Path, content: &[u8]) -> std::io::Result<bool> {
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    if dest.exists()
        && let Ok(existing) = tokio::fs::read(dest).await
        && existing == content
    {
        return Ok(false);
    }

    let tmp = dest.with_extension(format!("tmp.{}", std::process::id()));
    tokio::fs::write(&tmp, content).await?;
    tokio::fs::rename(&tmp, dest).await?;
    Ok(true)
}

/// Materializes NGINX OS configuration (`upstreams`, `tls`, `routing`, `l4`) onto disk.
///
/// Separate from `publish_bundle_to_shm` so NGINX config syntax can be tested (`-t`)
/// before committing SHM and reloading NGINX.
pub async fn materialize_nginx_configs(
    spec: &Spec,
    policy_dir: &Path,
    routing_dir: &Path,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    validate_spec_nginx_safety(spec)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;

    let mut changed = false;

    if upstream::materialize_upstreams(spec, policy_dir).await? {
        changed = true;
    }
    if tls::materialize_tls(spec, routing_dir).await? {
        changed = true;
    }
    if route::materialize_routes(spec, routing_dir).await? {
        changed = true;
    }

    let l4_path = routing_dir.join("active-l4-streams.conf");
    let l4_content = generate_l4_streams_conf(&spec.l4)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if atomic_write_if_changed(&l4_path, l4_content.as_bytes()).await? {
        info!("Updated active-l4-streams.conf");
        changed = true;
    }

    Ok(changed)
}
