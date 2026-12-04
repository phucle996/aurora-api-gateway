use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use aurora_engine::clock::coarse_sec;
use aurora_etp::EtpInstance;
use tokio::sync::{Notify, watch};

use crate::egress::openai_token_quota::arena::{
    FLAG_EXHAUSTED, FLAG_NEEDS_REFILL, HASH_EMPTY, HASH_LOCKED, MAX_CONSUMER_KEY_LEN,
    SharedUsageArena,
};
use crate::egress::openai_token_quota::providers::{
    ProviderState, ensure_schema, flush_batch, resolve_key_prefix,
};
use crate::error::PluginError;

pub(crate) struct QuotaSyncCtx {
    pub plugin_id: String,
    pub arena: Arc<SharedUsageArena>,
    pub notify: Arc<Notify>,
    pub connected: Arc<AtomicBool>,
    pub etp: Arc<EtpInstance>,
    pub micro_quota_batch: u64,
    pub batch_users: usize,
    pub sync_interval_ms: u64,
    pub task_weight: u32,
}

pub(crate) async fn run_sync_loop(
    ctx: QuotaSyncCtx,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), PluginError> {
    let io_timeout = Duration::from_millis(ctx.etp.pool.connect_timeout_ms.clamp(250, 10_000));
    let batch_i64 = i64::try_from(ctx.micro_quota_batch.max(1)).unwrap_or(i64::MAX / 2);
    let interval_dur = Duration::from_millis(ctx.sync_interval_ms.max(50));
    let exhausted_cooldown_secs = (ctx.sync_interval_ms.saturating_mul(10) / 1000).clamp(5, 30);
    let key_prefix = resolve_key_prefix(&ctx.etp);
    let mut state = ProviderState::new(&ctx.etp);
    let mut schema_ready = ensure_schema(&ctx.etp, &mut state, io_timeout)
        .await
        .is_ok();

    let mut dirty_indices: Vec<usize> = Vec::with_capacity(ctx.batch_users);
    let mut pending: Vec<(usize, String)> = Vec::with_capacity(ctx.batch_users);
    let mut key_buf = [0u8; MAX_CONSUMER_KEY_LEN];

    loop {
        tokio::select! {
            _ = ctx.notify.notified() => {}
            _ = tokio::time::sleep(interval_dur) => {}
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
            match ensure_schema(&ctx.etp, &mut state, io_timeout).await {
                Ok(()) => schema_ready = true,
                Err(err) => {
                    tracing::warn!(
                        plugin = %ctx.plugin_id,
                        etp_id = %ctx.etp.id,
                        error = %err,
                        "openai_token_quota schema bootstrap failed"
                    );
                    ctx.connected.store(false, Ordering::Relaxed);
                    continue;
                }
            }
        }

        ctx.arena.drain_dirty_slots(&mut dirty_indices);
        if dirty_indices.is_empty() {
            continue;
        }

        let now_sec = coarse_sec();
        let slots = ctx.arena.slots();
        pending.clear();

        for &idx in &dirty_indices {
            let Some(slot) = slots.get(idx) else {
                continue;
            };
            let hash = slot.consumer_hash.load(Ordering::Acquire);
            if hash == HASH_EMPTY || hash == HASH_LOCKED {
                continue;
            }
            let rem = slot.local_remaining.load(Ordering::Relaxed);
            let flags = slot.flags.load(Ordering::Relaxed);
            if (flags & FLAG_NEEDS_REFILL) == 0 && rem > ctx.arena.refill_watermark {
                continue;
            }
            if (flags & FLAG_EXHAUSTED) != 0
                && now_sec < slot.next_refill_sec.load(Ordering::Relaxed)
            {
                slot.flags.fetch_and(!FLAG_NEEDS_REFILL, Ordering::Relaxed);
                continue;
            }
            let Some(consumer_key) = SharedUsageArena::read_slot_key(slot, &mut key_buf) else {
                ctx.arena.mark_dirty(idx);
                continue;
            };
            let formatted = if key_prefix.is_empty() {
                format!("aurora:plugin:{}:{consumer_key}", ctx.plugin_id)
            } else {
                format!("{key_prefix}:plugin:{}:{consumer_key}", ctx.plugin_id)
            };
            pending.push((idx, formatted));
        }

        let mut offset = 0usize;
        while offset < pending.len() {
            let end = (offset + ctx.batch_users).min(pending.len());
            let chunk = &pending[offset..end];
            match flush_batch(&ctx.etp, &mut state, chunk, batch_i64, io_timeout).await {
                Ok(outcomes) => {
                    ctx.connected.store(true, Ordering::Relaxed);
                    for (slot_idx, leased) in outcomes {
                        let Some(slot) = slots.get(slot_idx) else {
                            continue;
                        };
                        if leased > 0 {
                            slot.local_remaining.fetch_add(leased, Ordering::Relaxed);
                            slot.next_refill_sec.store(0, Ordering::Relaxed);
                            slot.flags
                                .fetch_and(!(FLAG_NEEDS_REFILL | FLAG_EXHAUSTED), Ordering::Relaxed);
                        } else {
                            slot.next_refill_sec.store(
                                now_sec.saturating_add(exhausted_cooldown_secs),
                                Ordering::Relaxed,
                            );
                            slot.flags.fetch_or(FLAG_EXHAUSTED, Ordering::Relaxed);
                            slot.flags.fetch_and(!FLAG_NEEDS_REFILL, Ordering::Relaxed);
                        }
                    }
                    offset = end;
                }
                Err(err) => {
                    tracing::warn!(
                        plugin = %ctx.plugin_id,
                        etp_id = %ctx.etp.id,
                        kind = ?ctx.etp.kind,
                        error = %err,
                        "openai_token_quota sync batch failed"
                    );
                    ctx.connected.store(false, Ordering::Relaxed);
                    for &(slot_idx, _) in &pending[offset..] {
                        ctx.arena.mark_dirty(slot_idx);
                    }
                    break;
                }
            }
        }

        if ctx.task_weight < 50 {
            tokio::task::yield_now().await;
        }
    }

    Ok(())
}
