//! Google Cloud Memorystore (Redis / Valkey) ETP Adapter for `api_key_auth`.
//!
//! ```text
//!   GcpMemorystoreEtp (Standalone | Cluster) ──► resp_kv::lookup_resp(GET <prefix>:<sha256_hex>)
//! ```

use std::time::Duration;

use aurora_etp::EtpInstance;

use super::super::cache::ColdOutcome;
use super::resp_kv::lookup_resp;

/// Fetches an API key JSON record from a GCP Memorystore ETP by 64-byte SHA-256 hex digest.
pub async fn lookup(
    etp: &EtpInstance,
    key_prefix: &str,
    key_hex: &[u8; 64],
    timeout: Duration,
) -> (Option<u64>, ColdOutcome) {
    lookup_resp(etp, key_prefix, key_hex, timeout).await
}
