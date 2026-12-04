use std::sync::Arc;
use std::time::Duration;

use aurora_etp::EtpInstance;
use tokio::sync::watch;

use crate::ingress::rate_limit::providers::{
    ensure_schema, probe_health, push_and_read_totals, resolve_key_prefix,
};
use crate::ingress::rate_limit::store::{
    RateLimitStore, SOT_HEALTH_FAIL_CLOSED, SOT_HEALTH_FAIL_OPEN, SOT_HEALTH_OK,
};
use crate::ingress::rate_limit::{FallbackBehavior, RateLimitConfig};

pub async fn run_sot_sync_loop(
    etp: Arc<EtpInstance>,
    store: Arc<RateLimitStore>,
    config: RateLimitConfig,
    mut shutdown: watch::Receiver<bool>,
) {
    let prefix = resolve_key_prefix(&etp, &config.key_prefix);
    let interval = Duration::from_millis(config.sync_interval_ms.max(10));
    let io_timeout = Duration::from_millis(etp.pool.connect_timeout_ms.clamp(250, 5000));
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut schema_ready = false;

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

        if !schema_ready {
            match ensure_schema(&etp, io_timeout).await {
                Ok(()) => {
                    schema_ready = true;
                }
                Err(err) => {
                    tracing::warn!(
                        etp_id = %etp.id,
                        kind = ?etp.kind,
                        error = %err,
                        "rate_limit SoT schema bootstrap failed"
                    );
                    apply_failure_health(&store, config.fallback_behavior);
                    continue;
                }
            }
        }

        let deltas = store.collect_dirty_deltas(2048);
        if deltas.is_empty() {
            if store.sot_health() != SOT_HEALTH_OK {
                match probe_health(&etp, io_timeout).await {
                    Ok(()) => store.set_sot_health(SOT_HEALTH_OK),
                    Err(err) => {
                        tracing::warn!(
                            etp_id = %etp.id,
                            kind = ?etp.kind,
                            error = %err,
                            "rate_limit SoT health recovery probe failed"
                        );
                    }
                }
            }
            continue;
        }

        match push_and_read_totals(&etp, &prefix, &deltas, io_timeout).await {
            Ok(totals) => {
                store.set_sot_health(SOT_HEALTH_OK);
                store.reconcile_cluster_totals(&totals);
            }
            Err(err) => {
                tracing::warn!(
                    etp_id = %etp.id,
                    kind = ?etp.kind,
                    error = %err,
                    "rate_limit SoT sync failed"
                );
                store.requeue_failed_deltas(&deltas);
                apply_failure_health(&store, config.fallback_behavior);
            }
        }
    }
}

#[inline]
fn apply_failure_health(store: &RateLimitStore, fallback: FallbackBehavior) {
    let health = match fallback {
        FallbackBehavior::Memory => SOT_HEALTH_OK,
        FallbackBehavior::Allow => SOT_HEALTH_FAIL_OPEN,
        FallbackBehavior::Deny => SOT_HEALTH_FAIL_CLOSED,
    };
    store.set_sot_health(health);
}
