//! AWS ElastiCache Shadow Worker synchronization loop for `api_metering` (`sync.rs`).
//!
//! ```text
//!   Shadow Tick / Shutdown Signal
//!         ├─► state.collect_deltas() ──► push pipelined HINCRBY via client.rs
//!         ├─► Ok  ──► reconcile_balances(initial_balance - consumed_total)
//!         └─► Err ──► revert_in_flight_deltas(&deltas)
//! ```

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use aurora_etp::EtpInstance;

use crate::error::PluginError;
use crate::ingress::api_metering::algorithm::ShardedMeteringState;
use crate::ingress::api_metering::providers::aws_elasticache::client::flush_deltas;

/// Asynchronous Shadow Logistics loop reconciling local credit deltas with [`AwsElastiCacheEtp`].
pub async fn run_shadow_sync(
    etp: Arc<EtpInstance>,
    state: Arc<ShardedMeteringState>,
    sync_interval_ms: u64,
    key_prefix: String,
    initial_balance: i64,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), PluginError> {
    let mut interval = tokio::time::interval(Duration::from_millis(sync_interval_ms.max(10)));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let key_prefix_cfg = etp.aws_elasticache_config().ok().and_then(|c| c.key_prefix.clone());
    let effective_prefix = key_prefix_cfg.as_deref().unwrap_or(&key_prefix);
    let key = format!("{effective_prefix}:metering:consumed");
    let mut cmd_buf = Vec::with_capacity(8192);
    let mut read_buf = Vec::with_capacity(8192);

    loop {
        tokio::select! {
            _ = interval.tick() => {}
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
        if *shutdown.borrow() {
            break;
        }

        let deltas = state.collect_deltas();
        if deltas.is_empty() {
            continue;
        }

        match flush_deltas(&etp, &key, &deltas, &mut cmd_buf, &mut read_buf).await {
            Ok(results) => {
                let mut updates = Vec::with_capacity(results.len());
                for (idx, &res) in results.iter().enumerate() {
                    let (acc_hash, _) = deltas[idx];
                    updates.push((acc_hash, initial_balance.saturating_sub(res)));
                }
                state.reconcile_balances(&updates);
            }
            Err(e) => {
                state.revert_in_flight_deltas(&deltas);
                tracing::warn!(
                    etp_id = %etp.id,
                    error = %e,
                    "AwsElastiCache api_metering delta flush failed"
                );
            }
        }
    }

    Ok(())
}
