//! Control Worker application lifecycle:
//!   App::new(cfg)
//!     |-- create policy_dir & routing_dir + initial active-upstreams.conf
//!     |-- WorkerMode::Local        --> http_client = None
//!     '-- WorkerMode::ControlPlane --> HttpSyncClient::new(&cfg) (HTTP/HTTPS + TLS/mTLS)
//!   App::run(shutdown)
//!     '-- SpecSyncRunner::run(shutdown) --> [--once | background poll loop]

use crate::config::{Config, WorkerMode};
use crate::gateway_process::GatewayProcessManager;
use crate::sync;
use crate::sync::http_client::HttpSyncClient;
use anyhow::Result;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::info;

pub struct App {
    pub cfg: Arc<Config>,
    pub gateway: Arc<GatewayProcessManager>,
    pub http_client: Option<HttpSyncClient>,
}

impl App {
    pub async fn new(cfg: Arc<Config>) -> Result<Self> {
        info!(
            mode = ?cfg.mode,
            hostname = %cfg.hostname(),
            shm_path = aurora_engine::BUNDLE_SHM_PATH,
            "Initializing Aurora Dataplane v5 Control Worker"
        );

        tokio::fs::create_dir_all(&cfg.policy_dir).await?;
        tokio::fs::create_dir_all(&cfg.routing_dir).await?;

        let default_upstreams = cfg.policy_dir.join("active-upstreams.conf");
        if !default_upstreams.exists() {
            let _ = tokio::fs::write(
                &default_upstreams,
                "# Aurora API Gateway initial upstreams\n",
            )
            .await;
        }

        let gateway = GatewayProcessManager::new(cfg.gateway_bin.clone(), cfg.gateway_conf.clone());

        let http_client = match cfg.mode {
            WorkerMode::Local => None,
            WorkerMode::ControlPlane => {
                info!(controller_url = %cfg.controller_url, "Configuring Control Plane HTTP(S) sync client");
                Some(HttpSyncClient::new(&cfg)?)
            }
        };

        Ok(Self {
            cfg,
            gateway,
            http_client,
        })
    }

    pub async fn run(self: Arc<Self>, shutdown: CancellationToken) -> Result<()> {
        let runner = Arc::new(sync::spec::SpecSyncRunner::new(
            (*self.cfg).clone(),
            self.gateway.clone(),
            self.http_client.clone(),
        ));

        if self.cfg.once {
            runner.run(shutdown).await;
            return Ok(());
        }

        let r_shutdown = shutdown.clone();
        tokio::spawn(async move {
            runner.run(r_shutdown).await;
        });

        shutdown.cancelled().await;
        info!("Aurora Dataplane Control Worker shutdown complete");
        Ok(())
    }
}
