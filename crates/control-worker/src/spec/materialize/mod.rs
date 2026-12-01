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
use std::path::Path;
use tracing::info;

pub struct MaterializeResult {
    pub nginx_changed: bool,
    pub shm_seq: u64,
}

/// Precompiles ETPs (TLS DER + pins + seed DNS IPs) into a `#[repr(C)]` SHM ETP image,
/// packs the zero-JSON binary bundle, validates it, and publishes into A/B SHM.
pub async fn publish_bundle_to_shm(
    spec: &Spec,
    shm_path: &Path,
) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
    let snapshot = spec
        .to_compiled_snapshot()
        .map_err(|e| format!("bundle validation failed: {e}"))?;
    let etp_shm = compile_etps_to_shm_with_dns(&snapshot.etps)
        .await
        .map_err(|e| format!("bundle validation failed: ETP SHM precompile failed: {e}"))?;
    let payload = pack_compiled_bundle_shm(&etp_shm, &snapshot)
        .map_err(|e| format!("bundle validation failed: SHM pack failed: {e}"))?;
    // Validate full ETP SHM + plugin configs + inline cacheline limits BEFORE writing to SHM.
    compile_bundle_from_shm(&payload, None)
        .map_err(|e| format!("bundle validation failed: {e}"))?;

    if let Some(parent) = shm_path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent)?;
    }

    let path_str = shm_path
        .to_str()
        .ok_or("shm_path contains non-UTF-8 characters")?;
    let seq = BundleShmWriter::publish(path_str, snapshot.generation, &payload)
        .map_err(|e| format!("SHM A/B publish failed at {path_str}: {e:?}"))?;
    Ok(seq)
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
