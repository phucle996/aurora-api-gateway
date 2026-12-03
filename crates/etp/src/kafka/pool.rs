use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use arc_swap::ArcSwap;

use crate::arena::ReadyAcquire;
use crate::error::EtpError;
use crate::kafka::config::KafkaEtpConfig;
use crate::kafka::lease::KafkaLease;
use crate::kafka::sasl::KafkaSaslAuth;
use crate::pool::PoolCore;
use crate::tls::build_tls_target_for_host;
use crate::transport::{ColdConnectBlueprint, EtpStream};

pub(crate) struct KafkaNodePool {
    pub(crate) config: Arc<KafkaEtpConfig>,
    blueprints: Vec<ColdConnectBlueprint>,
    sasl: Arc<KafkaSaslAuth>,
    pub(crate) core: PoolCore<EtpStream>,
    broker_cursor: AtomicUsize,
}

impl KafkaNodePool {
    fn from_targets(
        config: Arc<KafkaEtpConfig>,
        targets: &[(&str, u16)],
        seed_first: Option<[u8; 16]>,
        sasl: Arc<KafkaSaslAuth>,
    ) -> Result<Self, EtpError> {
        let core = PoolCore::new(&config.pool);
        let connect_timeout = core.connect_timeout();
        let mut blueprints = Vec::with_capacity(targets.len());
        for (idx, (host, port)) in targets.iter().enumerate() {
            let tls_target = config
                .tls
                .as_ref()
                .map(|c| build_tls_target_for_host(&config.id, host, c))
                .transpose()?;
            let seed = if idx == 0 { seed_first } else { None };
            blueprints.push(ColdConnectBlueprint::new_with_seed(
                &config.id,
                host,
                *port,
                seed,
                tls_target,
                connect_timeout,
            ));
        }
        Ok(Self {
            config,
            blueprints,
            sasl,
            core,
            broker_cursor: AtomicUsize::new(0),
        })
    }

    #[cold]
    #[inline(never)]
    pub(crate) async fn connect_fresh(&self) -> Result<EtpStream, EtpError> {
        let count = self.blueprints.len();
        let start = self.broker_cursor.fetch_add(1, Ordering::Relaxed) % count;
        let timeout = self.core.connect_timeout();
        let mut last_err: Option<EtpError> = None;

        for offset in 0..count {
            match self.blueprints[(start + offset) % count]
                .connect_stream()
                .await
            {
                Ok(mut stream) => match self
                    .sasl
                    .authenticate(
                        &mut stream,
                        &self.config.id,
                        &self.config.sasl_username,
                        timeout,
                    )
                    .await
                {
                    Ok(()) => return Ok(stream),
                    Err(err) => last_err = Some(err),
                },
                Err(err) => last_err = Some(err),
            }
        }

        Err(last_err.unwrap_or_else(|| {
            EtpError::Config(format!("Kafka ETP '{}' has no brokers", self.config.id))
        }))
    }

    async fn warm(self: &Arc<Self>, count: usize) -> Result<(), EtpError> {
        PoolCore::warm(self, |p| &p.core, count, |p| async move {
            p.connect_fresh().await
        })
        .await
    }

    fn try_acquire(self: &Arc<Self>) -> Option<KafkaLease> {
        match self.core.try_acquire_slot() {
            ReadyAcquire::Hit(slot_idx) => Some(KafkaLease::new(Arc::clone(self), slot_idx)),
            ReadyAcquire::Empty { discarded } => {
                if discarded {
                    self.trigger_replenish();
                }
                None
            }
        }
    }

    #[inline]
    async fn acquire(self: &Arc<Self>) -> Result<KafkaLease, EtpError> {
        if let Some(lease) = self.try_acquire() {
            return Ok(lease);
        }
        let slot_idx = self
            .core
            .acquire_slow(&self.config.id, || self.connect_fresh())
            .await?;
        Ok(KafkaLease::new(Arc::clone(self), slot_idx))
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn trigger_replenish(self: &Arc<Self>) {
        PoolCore::spawn_replenish(
            self,
            |p| &p.core,
            |p| &p.config.id,
            "Kafka",
            |p| async move { p.connect_fresh().await },
        );
    }
}

struct KafkaBrokerEntry {
    node_id: i32,
    host: Box<str>,
    port: u16,
    pool: Arc<KafkaNodePool>,
}

pub struct KafkaEtp {
    pub config: Arc<KafkaEtpConfig>,
    bootstrap: Arc<KafkaNodePool>,
    sasl: Arc<KafkaSaslAuth>,
    broker_pools: ArcSwap<Vec<KafkaBrokerEntry>>,
}

impl fmt::Debug for KafkaEtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KafkaEtp")
            .field("id", &self.config.id)
            .field("brokers", &self.config.brokers)
            .field("client_id", &self.config.client_id)
            .field("sasl_mechanism", &self.config.sasl_mechanism)
            .field("broker_pools_len", &self.broker_pools.load().len())
            .field("baseline_slots", &self.bootstrap.core.baseline_slots())
            .field("total_slots", &self.bootstrap.core.total_slots())
            .field("page_count", &self.bootstrap.core.page_count())
            .field("idle_len", &self.bootstrap.core.ready_count())
            .finish()
    }
}

impl KafkaEtp {
    pub fn from_compiled(config: KafkaEtpConfig) -> Result<Self, EtpError> {
        Self::new(config)
    }

    pub fn new(config: KafkaEtpConfig) -> Result<Self, EtpError> {
        if config.resolved_brokers.is_empty() {
            return Err(EtpError::Config(format!(
                "Kafka ETP '{}' has no brokers",
                config.id
            )));
        }

        let sasl = Arc::new(KafkaSaslAuth::new(&config)?);
        let config = Arc::new(config);
        let targets: Vec<(&str, u16)> = config
            .resolved_brokers
            .iter()
            .map(|(h, p)| (h.as_str(), *p))
            .collect();
        let bootstrap = Arc::new(KafkaNodePool::from_targets(
            Arc::clone(&config),
            &targets,
            config.seed_ip,
            Arc::clone(&sasl),
        )?);

        Ok(Self {
            config,
            bootstrap,
            sasl,
            broker_pools: ArcSwap::from_pointee(Vec::new()),
        })
    }

    pub fn update_brokers(&self, brokers: &[(i32, String, u16)]) -> Result<(), EtpError> {
        if brokers.len() <= 1 && self.config.resolved_brokers.len() == 1 {
            if !self.broker_pools.load().is_empty() {
                self.broker_pools.store(Arc::new(Vec::new()));
            }
            return Ok(());
        }

        let current = self.broker_pools.load();
        let mut next = Vec::with_capacity(brokers.len());
        for (node_id, host, port) in brokers {
            if let Some(existing) = current
                .iter()
                .find(|b| b.node_id == *node_id && b.host.as_ref() == host.as_str() && b.port == *port)
            {
                next.push(KafkaBrokerEntry {
                    node_id: existing.node_id,
                    host: existing.host.clone(),
                    port: existing.port,
                    pool: Arc::clone(&existing.pool),
                });
                continue;
            }

            let target = [(host.as_str(), *port)];
            let pool = Arc::new(KafkaNodePool::from_targets(
                Arc::clone(&self.config),
                &target,
                None,
                Arc::clone(&self.sasl),
            )?);
            next.push(KafkaBrokerEntry {
                node_id: *node_id,
                host: host.as_str().into(),
                port: *port,
                pool,
            });
        }
        self.broker_pools.store(Arc::new(next));
        Ok(())
    }

    #[inline]
    pub async fn acquire_for_broker(&self, node_id: i32) -> Result<KafkaLease, EtpError> {
        let target_pool = {
            let pools = self.broker_pools.load();
            if pools.is_empty() {
                None
            } else {
                Some(
                    pools
                        .iter()
                        .find(|b| b.node_id == node_id)
                        .map(|b| Arc::clone(&b.pool))
                        .ok_or_else(|| {
                            EtpError::Config(format!(
                                "Kafka ETP '{}' has no pool for broker node_id {node_id}",
                                self.config.id
                            ))
                        })?,
                )
            }
        };
        match target_pool {
            Some(pool) => pool.acquire().await,
            None => self.bootstrap.acquire().await,
        }
    }

    pub async fn warm(&self, count: usize) -> Result<(), EtpError> {
        self.bootstrap.warm(count).await
    }

    pub fn try_acquire(&self) -> Option<KafkaLease> {
        self.bootstrap.try_acquire()
    }

    #[inline]
    pub async fn acquire(&self) -> Result<KafkaLease, EtpError> {
        self.bootstrap.acquire().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity};

    #[test]
    fn test_kafka_update_brokers_reuses_unchanged_node_pools() {
        let entry = EtpEntryConfig {
            id: "kafka-cluster".into(),
            kind: EtpKind::Kafka,
            security: EtpTransportSecurity::Plain,
            pool: EtpPoolSettings::default(),
            tls: None,
            settings: serde_json::json!({
                "brokers": ["127.0.0.1:9092", "127.0.0.1:9093"]
            }),
        };
        let cfg = KafkaEtpConfig::compile(&entry).unwrap();
        let etp = KafkaEtp::new(cfg).unwrap();

        etp.update_brokers(&[
            (1, "127.0.0.1".into(), 9092),
            (2, "127.0.0.1".into(), 9093),
        ])
        .unwrap();
        let ptr_before = {
            let pools = etp.broker_pools.load();
            assert_eq!(pools.len(), 2);
            Arc::as_ptr(&pools[0].pool)
        };

        etp.update_brokers(&[
            (1, "127.0.0.1".into(), 9092),
            (3, "127.0.0.1".into(), 9094),
        ])
        .unwrap();
        let pools_after = etp.broker_pools.load();
        assert_eq!(pools_after.len(), 2);
        assert_eq!(Arc::as_ptr(&pools_after[0].pool), ptr_before);
        assert_eq!(pools_after[1].node_id, 3);
    }
}
