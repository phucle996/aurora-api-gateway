//! Sharded Single-Flight Coordinator (`api_key_auth::inflight`).
//!
//! ```text
//!   Cold Cache Miss (`fp: u128`, `tag7: u8`, `key_hex: [u8; 64]`)
//!        │
//!        ▼
//!   InFlightCoordinator::lookup_coalesced()  [64 Shards x 64 Slots = 4,096 concurrent keys]
//!        ├── [Leader]    ──► providers::lookup_api_key(etp, params, &key_hex).await
//!        │                     ├─► Commit leader core lane via `cache.commit_outcome_on_lane`
//!        │                     └─► Broadcast `(record_exp, ColdOutcome)` to Followers
//!        ├── [Follower]  ──► Await broadcast -> Commit on Follower's own core lane -> return
//!        └── [Saturated] ──► Direct `providers::lookup_api_key(...)` fallback
//!
//!   Shadow Stale Revalidation (`aurora-shadow-{id}`):
//!        └──► `revalidate_on_shadow()` -> lookup ETP -> commit back onto `origin_lane`
//! ```

use std::sync::Mutex;

use rustc_hash::FxHashMap;
use tokio::sync::broadcast;
use aurora_etp::EtpInstance;

use super::cache::{ApiKeyCache, ColdOutcome};
use super::providers::{self, ApiKeyCallParams};

/// Number of cache-line-aligned single-flight mutex stripes.
pub const INFLIGHT_SHARDS: usize = 64;

/// Hard upper bound per shard to keep map growth strictly bounded (`4,096` total in-flight).
pub const MAX_INFLIGHT_PER_SHARD: usize = 64;

#[derive(Clone)]
struct BroadcastResult {
    record_exp: Option<u64>,
    outcome: ColdOutcome,
}

enum InFlightSlot {
    Leader(broadcast::Sender<BroadcastResult>, usize),
    Follower(broadcast::Receiver<BroadcastResult>),
    Saturated,
}

#[repr(align(64))]
struct InFlightShard {
    entries: Mutex<FxHashMap<u128, broadcast::Sender<BroadcastResult>>>,
}

/// Sharded single-flight coordinator keyed purely by 128-bit salted key fingerprint `fp: u128`.
pub struct InFlightCoordinator {
    shards: Box<[InFlightShard]>,
}

impl Default for InFlightCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl InFlightCoordinator {
    /// Allocates 64 cache-line-aligned single-flight shards.
    pub fn new() -> Self {
        let mut shards = Vec::with_capacity(INFLIGHT_SHARDS);
        for _ in 0..INFLIGHT_SHARDS {
            shards.push(InFlightShard {
                entries: Mutex::new(FxHashMap::default()),
            });
        }
        Self {
            shards: shards.into_boxed_slice(),
        }
    }

    fn enter(&self, fp: u128) -> InFlightSlot {
        let shard_idx = (fp as usize) & (INFLIGHT_SHARDS - 1);
        let mut guard = match self.shards[shard_idx].entries.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(tx) = guard.get(&fp) {
            return InFlightSlot::Follower(tx.subscribe());
        }
        if guard.len() >= MAX_INFLIGHT_PER_SHARD {
            return InFlightSlot::Saturated;
        }
        let (tx, _) = broadcast::channel(1);
        guard.insert(fp, tx.clone());
        InFlightSlot::Leader(tx, shard_idx)
    }

    fn remove(&self, fp: u128, shard_idx: usize) {
        if let Ok(mut guard) = self.shards[shard_idx].entries.lock() {
            guard.remove(&fp);
        }
    }

    /// Executes single-flight ETP lookup, committing the response onto both Leader & Follower lanes.
    #[allow(clippy::too_many_arguments)]
    pub async fn lookup_coalesced(
        &self,
        etp: &EtpInstance,
        params: &ApiKeyCallParams,
        cache: &ApiKeyCache,
        fp: u128,
        tag7: u8,
        key_hex: &[u8; 64],
    ) -> ColdOutcome {
        let lane = cache.current_lane_idx();
        match self.enter(fp) {
            InFlightSlot::Follower(mut rx) => match rx.recv().await {
                Ok(res) => {
                    if cache.is_enabled() {
                        let now = aurora_engine::clock::coarse_sec();
                        cache.commit_outcome_on_lane(
                            lane,
                            fp,
                            tag7,
                            res.record_exp,
                            &res.outcome,
                            now,
                        );
                    }
                    res.outcome
                }
                Err(_) => {
                    let (record_exp, outcome) =
                        providers::lookup_api_key(etp, params, key_hex).await;
                    if cache.is_enabled() {
                        let now = aurora_engine::clock::coarse_sec();
                        cache.commit_outcome_on_lane(lane, fp, tag7, record_exp, &outcome, now);
                    }
                    outcome
                }
            },
            InFlightSlot::Saturated => {
                let (record_exp, outcome) =
                    providers::lookup_api_key(etp, params, key_hex).await;
                if cache.is_enabled() {
                    let now = aurora_engine::clock::coarse_sec();
                    cache.commit_outcome_on_lane(lane, fp, tag7, record_exp, &outcome, now);
                }
                outcome
            }
            InFlightSlot::Leader(tx, shard_idx) => {
                let guard = InFlightLeaderGuard {
                    coord: self,
                    fp,
                    shard_idx,
                    tx: Some(tx),
                    finished: false,
                };
                let (record_exp, outcome) =
                    providers::lookup_api_key(etp, params, key_hex).await;
                if cache.is_enabled() {
                    let now = aurora_engine::clock::coarse_sec();
                    cache.commit_outcome_on_lane(lane, fp, tag7, record_exp, &outcome, now);
                }
                guard.complete(record_exp, &outcome);
                outcome
            }
        }
    }
}

struct InFlightLeaderGuard<'a> {
    coord: &'a InFlightCoordinator,
    fp: u128,
    shard_idx: usize,
    tx: Option<broadcast::Sender<BroadcastResult>>,
    finished: bool,
}

impl<'a> InFlightLeaderGuard<'a> {
    fn complete(mut self, record_exp: Option<u64>, outcome: &ColdOutcome) {
        self.coord.remove(self.fp, self.shard_idx);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(BroadcastResult {
                record_exp,
                outcome: outcome.clone(),
            });
        }
        self.finished = true;
    }
}

impl Drop for InFlightLeaderGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.coord.remove(self.fp, self.shard_idx);
            if let Some(tx) = self.tx.take() {
                drop(tx);
            }
        }
    }
}

/// Background shadow task entry renewing stale keys without blocking frontline traffic workers.
pub async fn revalidate_on_shadow(
    etp: &EtpInstance,
    params: &ApiKeyCallParams,
    cache: &ApiKeyCache,
    origin_lane: usize,
    fp: u128,
    tag7: u8,
    key_hex: &[u8; 64],
) {
    let (record_exp, outcome) = providers::lookup_api_key(etp, params, key_hex).await;
    if matches!(outcome, ColdOutcome::Unavailable) {
        cache.finish_revalidation_on_lane(origin_lane, fp, tag7);
        return;
    }
    let now = aurora_engine::clock::coarse_sec();
    cache.commit_outcome_on_lane(origin_lane, fp, tag7, record_exp, &outcome, now);
}
