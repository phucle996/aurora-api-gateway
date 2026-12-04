use std::sync::Arc;
use std::time::Duration;

use aurora_etp::EtpInstance;
use tokio::sync::watch;

use super::providers::{
    ProviderState, ensure_schema, flush_deltas, resolve_key_prefix,
};
use super::store::ShardedMeteringState;

pub async fn run_sync_loop(
    etp: Arc<EtpInstance>,
    state: Arc<ShardedMeteringState>,
    sync_interval_ms: u64,
    key_prefix: String,
    initial_balance: i64,
    mut shutdown: watch::Receiver<bool>,
) {
    let effective_prefix = resolve_key_prefix(&etp, &key_prefix);
    let io_timeout = Duration::from_millis(etp.pool.connect_timeout_ms.clamp(250, 5000));
    let mut interval = tokio::time::interval(Duration::from_millis(sync_interval_ms.max(10)));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut provider_state = ProviderState::new();
    let mut schema_ready = false;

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

        if !schema_ready {
            match ensure_schema(&etp, &mut provider_state, io_timeout).await {
                Ok(()) => schema_ready = true,
                Err(err) => {
                    tracing::warn!(
                        etp_id = %etp.id,
                        kind = ?etp.kind,
                        error = %err,
                        "api_metering SoT schema bootstrap failed"
                    );
                    continue;
                }
            }
        }

        flush_once(
            &etp,
            &effective_prefix,
            &state,
            initial_balance,
            &mut provider_state,
            io_timeout,
        )
        .await;
    }

    if !schema_ready && ensure_schema(&etp, &mut provider_state, io_timeout).await.is_ok() {
        schema_ready = true;
    }
    if schema_ready {
        flush_once(
            &etp,
            &effective_prefix,
            &state,
            initial_balance,
            &mut provider_state,
            io_timeout,
        )
        .await;
    }
}

async fn flush_once(
    etp: &Arc<EtpInstance>,
    key_prefix: &str,
    state: &ShardedMeteringState,
    initial_balance: i64,
    provider_state: &mut ProviderState,
    io_timeout: Duration,
) {
    let deltas = state.collect_deltas();
    if deltas.is_empty() {
        return;
    }

    let report = flush_deltas(etp, key_prefix, &deltas, provider_state, io_timeout).await;

    if !report.committed.is_empty() {
        let mut updates = Vec::with_capacity(report.committed.len());
        for (acc_hash, global_consumed) in report.committed {
            updates.push((acc_hash, initial_balance.saturating_sub(global_consumed)));
        }
        state.reconcile_balances(&updates);
    }

    if !report.retryable.is_empty() {
        state.revert_in_flight_deltas(&report.retryable);
    }

    if !report.ambiguous.is_empty() {
        state.clear_in_flight_deltas(&report.ambiguous);
    }

    if let Some(err) = report.error {
        tracing::warn!(
            etp_id = %etp.id,
            kind = ?etp.kind,
            error = %err,
            "api_metering SoT delta flush encountered an error"
        );
    }
}
