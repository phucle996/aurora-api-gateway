//! AWS ElastiCache Shadow Worker synchronization loop (`sync.rs`).
//!
//! ```text
//!   Shadow Tick / Shutdown Signal
//!         │
//!         ├─► 1. Drain up to 2048 DirtyKeyDelta entries from RateLimitArena
//!         ├─► 2. Push & read cluster totals via providers::aws_elasticache::client
//!         │     ├─ Ok  ──► set SOT_HEALTH_OK, reconcile_cluster_totals()
//!         │     └─ Err ──► requeue_failed_deltas(), update health per FallbackBehavior
//!         └─► Repeat until shutdown watch channel flips true
//! ```

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use aurora_etp::EtpInstance;

use crate::ingress::rate_limit::arena::{
    RateLimitArena, SOT_HEALTH_FAIL_CLOSED, SOT_HEALTH_FAIL_OPEN, SOT_HEALTH_OK,
};
use crate::ingress::rate_limit::providers::aws_elasticache::client::push_and_read_totals;
use crate::ingress::rate_limit::validation::{FallbackBehavior, RateLimitConfig};

/// Runs the periodic Shadow SoT sync loop for AWS ElastiCache until shutdown.
pub async fn run_sot_sync_loop(
    etp: Arc<EtpInstance>,
    arena: Arc<RateLimitArena>,
    config: RateLimitConfig,
    mut shutdown: watch::Receiver<bool>,
) {
    let prefix = etp.aws_elasticache_config()
        .ok()
        .and_then(|c| c.key_prefix.clone())
        .unwrap_or_else(|| config.key_prefix.clone());
    let interval = Duration::from_millis(config.sync_interval_ms.max(10));
    let io_timeout = Duration::from_millis(etp.pool.connect_timeout_ms.clamp(250, 5000));
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
        if *shutdown.borrow() {
            break;
        }

        let deltas = arena.collect_dirty_deltas(2048);
        if deltas.is_empty() {
            continue;
        }

        match push_and_read_totals(&etp, &prefix, &deltas, io_timeout).await {
            Ok(totals) => {
                arena.set_sot_health(SOT_HEALTH_OK);
                arena.reconcile_cluster_totals(&totals);
            }
            Err(err) => {
                tracing::warn!(
                    etp_id = %etp.id,
                    error = %err,
                    "AwsElastiCache rate_limit SoT sync failed"
                );
                arena.requeue_failed_deltas(&deltas);
                let health = match config.fallback_behavior {
                    FallbackBehavior::Memory => SOT_HEALTH_OK,
                    FallbackBehavior::Allow => SOT_HEALTH_FAIL_OPEN,
                    FallbackBehavior::Deny => SOT_HEALTH_FAIL_CLOSED,
                };
                arena.set_sot_health(health);
            }
        }
    }
}
