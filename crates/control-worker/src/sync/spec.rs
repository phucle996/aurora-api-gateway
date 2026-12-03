//! Declarative Spec Synchronization & Atomic NGINX/SHM Activation Pipeline:
//!   WorkerMode::Local        --> watch local JSON file --> apply_spec_content()
//!   WorkerMode::ControlPlane --> HttpSyncClient::sync_spec(current_hash)
//!                                  |-- InSync  --> no-op
//!                                  '-- Updated --> apply_spec_content() --> report_spec()
//!
//!   apply_spec_content(body, expected_hash):
//!     1. SHA-256 + JSON parse + compile_validated_bundle_bytes()
//!     2. DiskConfigBackup::capture() --> materialize_nginx_configs() --> nginx -t
//!     3. publish_compiled_payload(SHM) --> nginx -s reload (rollback disk + SHM on error)
//!     4. Persist node-spec.json (control-plane warm restart cache)

use crate::config::{Config, WorkerMode};
use crate::gateway_process::GatewayProcessManager;
use crate::spec::materialize::{
    compile_validated_bundle_bytes, materialize_nginx_configs, publish_compiled_payload,
};
use crate::spec::schema::{Spec, compute_sha256};
use crate::sync::http_client::{HttpSyncClient, SpecPollResponse};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

struct DirBackupSnapshot {
    dir: PathBuf,
    entries: Vec<(String, Vec<u8>)>,
}

struct CompiledBundleBackup {
    generation: u64,
    payload: Vec<u8>,
}

/// Snapshot of NGINX config + TLS files on disk before mutation so failed activations rollback cleanly.
struct DiskConfigBackup {
    files: Vec<(PathBuf, Option<Vec<u8>>)>,
    managed_dirs: Vec<DirBackupSnapshot>,
}

impl DiskConfigBackup {
    async fn capture(policy_dir: &Path, routing_dir: &Path) -> std::io::Result<Self> {
        let targets = [
            policy_dir.join("active-upstreams.conf"),
            routing_dir.join("active-domain-routing.conf"),
            routing_dir.join("active-l4-streams.conf"),
        ];
        let mut files = Vec::with_capacity(targets.len());
        for path in targets {
            let content = if path.exists() {
                Some(tokio::fs::read(&path).await?)
            } else {
                None
            };
            files.push((path, content));
        }

        let dir_targets = [routing_dir.join("certs"), routing_dir.join("origin-tls")];
        let mut managed_dirs = Vec::with_capacity(dir_targets.len());
        for dir in dir_targets {
            let mut entries = Vec::new();
            if dir.exists() {
                let mut rd = tokio::fs::read_dir(&dir).await?;
                while let Some(entry) = rd.next_entry().await? {
                    if entry.file_type().await?.is_file() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        let bytes = tokio::fs::read(entry.path()).await?;
                        entries.push((name, bytes));
                    }
                }
            }
            managed_dirs.push(DirBackupSnapshot { dir, entries });
        }
        Ok(Self {
            files,
            managed_dirs,
        })
    }

    async fn restore(self) -> std::io::Result<()> {
        for (path, content) in self.files {
            match content {
                Some(bytes) => tokio::fs::write(&path, bytes).await?,
                None => {
                    if path.exists() {
                        let _ = tokio::fs::remove_file(&path).await;
                    }
                }
            }
        }
        for snapshot in self.managed_dirs {
            if snapshot.dir.exists() {
                let mut rd = tokio::fs::read_dir(&snapshot.dir).await?;
                while let Some(entry) = rd.next_entry().await? {
                    if entry.file_type().await?.is_file() {
                        let _ = tokio::fs::remove_file(entry.path()).await;
                    }
                }
            }
            if !snapshot.entries.is_empty() {
                tokio::fs::create_dir_all(&snapshot.dir).await?;
                for (name, bytes) in snapshot.entries {
                    let target = snapshot.dir.join(name);
                    tokio::fs::write(&target, bytes).await?;
                }
            }
        }
        Ok(())
    }
}

pub struct SpecSyncRunner {
    cfg: Config,
    gateway: Arc<GatewayProcessManager>,
    http_client: Option<HttpSyncClient>,
    spec_path: PathBuf,
    shm_path: PathBuf,
    current_hash: Arc<Mutex<String>>,
    last_good_bundle: Arc<Mutex<Option<CompiledBundleBackup>>>,
}

impl SpecSyncRunner {
    pub fn new(
        cfg: Config,
        gateway: Arc<GatewayProcessManager>,
        http_client: Option<HttpSyncClient>,
    ) -> Self {
        let spec_path = cfg.effective_spec_file();
        Self {
            cfg,
            gateway,
            http_client,
            spec_path,
            shm_path: PathBuf::from(aurora_engine::BUNDLE_SHM_PATH),
            current_hash: Arc::new(Mutex::new(String::new())),
            last_good_bundle: Arc::new(Mutex::new(None)),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_shm_path(
        cfg: Config,
        gateway: Arc<GatewayProcessManager>,
        http_client: Option<HttpSyncClient>,
        shm_path: PathBuf,
    ) -> Self {
        let spec_path = cfg.effective_spec_file();
        Self {
            cfg,
            gateway,
            http_client,
            spec_path,
            shm_path,
            current_hash: Arc::new(Mutex::new(String::new())),
            last_good_bundle: Arc::new(Mutex::new(None)),
        }
    }

    pub async fn apply_spec_content(&self, body: &str, expected_hash: &str) -> Result<u64, String> {
        let calculated_hash = compute_sha256(body.as_bytes());
        if !expected_hash.is_empty() && calculated_hash != expected_hash {
            return Err(format!(
                "Checksum mismatch: expected {expected_hash}, got {calculated_hash}"
            ));
        }

        let spec = Spec::parse_json(body).map_err(|e| format!("JSON parse error: {e}"))?;

        // 1. Validate plugins, ETP SHM, and packed binary bundle BEFORE touching disk NGINX configs.
        let (generation, payload) = compile_validated_bundle_bytes(&spec)
            .await
            .map_err(|e| format!("failed to compile v5 bundle: {e}"))?;

        // 2. Capture rollback snapshot before overwriting NGINX configs or cleaning stale certs.
        let backup = DiskConfigBackup::capture(&self.cfg.policy_dir, &self.cfg.routing_dir)
            .await
            .map_err(|e| format!("failed to capture NGINX config backup: {e}"))?;

        let nginx_changed = match materialize_nginx_configs(
            &spec,
            &self.cfg.policy_dir,
            &self.cfg.routing_dir,
        )
        .await
        {
            Ok(changed) => changed,
            Err(e) => {
                let _ = backup.restore().await;
                return Err(format!("failed to materialize NGINX configs: {e}"));
            }
        };

        let has_nginx_bin = !self.cfg.gateway_bin.as_os_str().is_empty();
        if nginx_changed && has_nginx_bin
            && let Err(e) = self.gateway.test_config(&self.cfg.gateway_conf).await
        {
            let _ = backup.restore().await;
            return Err(format!("NGINX config test failed after spec update: {e}"));
        }

        // 3. Publish validated v5 bundle to A/B SHM so newly forked NGINX workers boot on it.
        publish_compiled_payload(&self.shm_path, generation, &payload)
            .map_err(|e| format!("failed to publish v5 bundle to SHM: {e}"))?;

        // 4. Reload NGINX; roll back BOTH disk configs and SHM on reload failure.
        if nginx_changed && has_nginx_bin
            && let Err(e) = self.gateway.reload().await
        {
            let _ = backup.restore().await;
            let prev_guard = self.last_good_bundle.lock().await;
            if let Some(prev) = prev_guard.as_ref() {
                let _ = publish_compiled_payload(&self.shm_path, prev.generation, &prev.payload);
            } else {
                let _ = tokio::fs::remove_file(&self.shm_path).await;
            }
            return Err(format!("failed to reload NGINX after spec update: {e}"));
        }
        if nginx_changed && has_nginx_bin {
            info!("NGINX reloaded successfully with updated config");
        }

        // 5. Persist node-spec.json in control-plane mode for warm restart recovery.
        if self.cfg.mode == WorkerMode::ControlPlane {
            let baseline_path = self.cfg.policy_dir.join("node-spec.json");
            let tmp = baseline_path.with_extension(format!("tmp.{}", std::process::id()));
            tokio::fs::write(&tmp, body.as_bytes())
                .await
                .map_err(|e| format!("Failed to write temp spec: {e}"))?;
            tokio::fs::rename(&tmp, &baseline_path)
                .await
                .map_err(|e| format!("Failed to commit node-spec.json: {e}"))?;
        }

        *self.last_good_bundle.lock().await = Some(CompiledBundleBackup {
            generation,
            payload,
        });
        *self.current_hash.lock().await = calculated_hash;
        Ok(generation)
    }

    pub async fn sync_once_local(&self) -> Result<bool, String> {
        if !self.spec_path.exists() {
            return Ok(false);
        }
        let body = tokio::fs::read_to_string(&self.spec_path)
            .await
            .map_err(|e| format!("failed reading {}: {e}", self.spec_path.display()))?;
        let hash = compute_sha256(body.as_bytes());
        if *self.current_hash.lock().await == hash {
            return Ok(false);
        }
        let generation = self.apply_spec_content(&body, &hash).await?;
        info!(
            mode = "local",
            spec_file = %self.spec_path.display(),
            generation = generation,
            hash = %hash,
            "Applied local v5 JSON bundle"
        );
        Ok(true)
    }

    pub async fn sync_once_control_plane(&self) {
        let Some(ref http_client) = self.http_client else {
            return;
        };
        let local_hash = self.current_hash.lock().await.clone();
        match http_client.sync_spec(&local_hash).await {
            Ok(SpecPollResponse::InSync) => {
                debug!(hash = %local_hash, "NodeSpec is in sync via HTTP");
            }
            Ok(SpecPollResponse::Updated {
                release_id,
                hash,
                spec_json,
            }) => match self.apply_spec_content(&spec_json, &hash).await {
                Ok(generation) => {
                    info!(
                        generation = generation,
                        release_id = release_id,
                        hash = %hash,
                        "Applied v5 JSON bundle from Control Plane"
                    );
                    let _ = http_client
                        .report_spec(release_id, &hash, "applied", "ok")
                        .await;
                }
                Err(err) => {
                    error!(error = %err, "Failed to apply NodeSpec from HTTP sync");
                    let _ = http_client
                        .report_spec(release_id, &hash, "failed", &err)
                        .await;
                }
            },
            Err(e) => {
                debug!(error = %e, "HTTP sync_spec failed (offline / retrying)");
            }
        }
    }

    pub async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        match self.cfg.mode {
            WorkerMode::Local => {
                if let Err(err) = self.sync_once_local().await {
                    error!(error = %err, "Initial local JSON bundle apply failed");
                }
                if self.cfg.once {
                    return;
                }

                let poll = Duration::from_millis(self.cfg.watch_ms.max(100));
                let mut last_meta: Option<(u64, Option<SystemTime>)> = None;

                loop {
                    tokio::select! {
                        _ = shutdown.cancelled() => {
                            info!("Local SpecSync runner exiting");
                            break;
                        }
                        _ = tokio::time::sleep(poll) => {
                            let meta_now = tokio::fs::metadata(&self.spec_path)
                                .await
                                .ok()
                                .map(|m| (m.len(), m.modified().ok()));
                            if meta_now.is_some() && meta_now != last_meta {
                                match self.sync_once_local().await {
                                    Ok(_) => {
                                        last_meta = meta_now;
                                    }
                                    Err(err) => {
                                        warn!(error = %err, "Local JSON reload failed; retaining active SHM bundle");
                                    }
                                }
                            }
                        }
                    }
                }
            }
            WorkerMode::ControlPlane => {
                // Warm bootstrap from local baseline cache if present.
                let baseline_path = self.cfg.policy_dir.join("node-spec.json");
                if baseline_path.exists()
                    && let Ok(raw) = tokio::fs::read_to_string(&baseline_path).await
                {
                    let h = compute_sha256(raw.as_bytes());
                    if let Err(err) = self.apply_spec_content(&raw, &h).await {
                        warn!(error = %err, "Failed to activate baseline node-spec.json");
                    }
                }
                if self.cfg.once {
                    self.sync_once_control_plane().await;
                    return;
                }

                let interval = Duration::from_secs(self.cfg.sync_interval_secs.max(1));
                loop {
                    tokio::select! {
                        _ = shutdown.cancelled() => {
                            info!("ControlPlane SpecSync runner exiting");
                            break;
                        }
                        _ = tokio::time::sleep(interval) => {
                            self.sync_once_control_plane().await;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::{BundleShmReader, ShmReadStatus};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[tokio::test]
    async fn failed_nginx_activation_does_not_advance_spec_hash_or_publish_shm() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("aurora-cw-fail-{unique}"));
        let policy_dir = base.join("policy");
        let routing_dir = base.join("routing");
        let shm_path = base.join("bundle.shm");
        fs::create_dir_all(&policy_dir).unwrap();
        fs::create_dir_all(&routing_dir).unwrap();

        let nginx_bin = base.join("nginx-fails");
        fs::write(&nginx_bin, "#!/bin/sh\nexit 1\n").unwrap();
        let mut perms = fs::metadata(&nginx_bin).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&nginx_bin, perms).unwrap();

        let cfg = Config {
            mode: WorkerMode::Local,
            hostname: "node-test".into(),
            gateway_bin: nginx_bin.clone(),
            gateway_conf: base.join("nginx.conf"),
            policy_dir,
            routing_dir,
            ..Default::default()
        };
        let gateway = GatewayProcessManager::new(nginx_bin, cfg.gateway_conf.clone());
        let runner = SpecSyncRunner::new_with_shm_path(cfg, gateway, None, shm_path.clone());

        let body = r#"{"version":5,"release_id":7}"#;
        let err = runner
            .apply_spec_content(body, &compute_sha256(body.as_bytes()))
            .await
            .unwrap_err();
        assert!(err.contains("NGINX config test failed"));
        assert!(runner.current_hash.lock().await.is_empty());
        assert!(!shm_path.exists());

        let _ = fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn local_mode_watches_and_publishes_standalone_json() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("aurora-cw-local-{unique}"));
        let policy_dir = base.join("policy");
        let routing_dir = base.join("routing");
        let spec_file = base.join("dataplane.json");
        let shm_path = base.join("bundle.shm");
        fs::create_dir_all(&policy_dir).unwrap();
        fs::create_dir_all(&routing_dir).unwrap();

        fs::write(
            &spec_file,
            r#"{
                "version": 5,
                "release_id": 10,
                "ingress_plugins": [
                    {"id":"hm","kind":"header_mutation","config":{"set_headers":{"x-local":"1"}}}
                ],
                "routes": [
                    {"name":"api-route","host":"*","path_prefix":"/api","ingress":["hm"],"egress":[]}
                ]
            }"#,
        )
        .unwrap();

        let cfg = Config {
            mode: WorkerMode::Local,
            spec_file: Some(spec_file),
            once: true,
            hostname: "standalone".into(),
            policy_dir,
            routing_dir,
            ..Default::default()
        };
        let gateway = GatewayProcessManager::new(cfg.gateway_bin.clone(), cfg.gateway_conf.clone());
        let runner = Arc::new(SpecSyncRunner::new_with_shm_path(
            cfg,
            gateway,
            None,
            shm_path.clone(),
        ));
        runner.run(CancellationToken::new()).await;

        let mut reader = BundleShmReader::new(shm_path.to_str().unwrap()).unwrap();
        let mut raw = Vec::new();
        assert!(matches!(
            reader.try_read_into(&mut raw),
            ShmReadStatus::Updated { generation: 10, .. }
        ));

        let _ = fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn proof_cw_bug_failed_reload_must_rollback_disk_and_shm() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("aurora-cw-rollback-{unique}"));
        let policy_dir = base.join("policy");
        let routing_dir = base.join("routing");
        let shm_path = base.join("bundle.shm");
        let marker = base.join("fail_reload");
        fs::create_dir_all(&policy_dir).unwrap();
        fs::create_dir_all(&routing_dir).unwrap();

        // Mock nginx binary: `-t` always exits 0; `-s reload` fails when marker file exists.
        let nginx_bin = base.join("mock-nginx");
        fs::write(
            &nginx_bin,
            format!(
                "#!/bin/sh\ncase \" $* \" in\n  *\" -s reload \"*) if [ -f \"{}\" ]; then exit 1; fi ;;\nesac\nexit 0\n",
                marker.display()
            ),
        )
        .unwrap();
        let mut perms = fs::metadata(&nginx_bin).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&nginx_bin, perms).unwrap();

        let cfg = Config {
            mode: WorkerMode::Local,
            hostname: "rollback-node".into(),
            gateway_bin: nginx_bin.clone(),
            gateway_conf: base.join("nginx.conf"),
            policy_dir: policy_dir.clone(),
            routing_dir: routing_dir.clone(),
            ..Default::default()
        };
        let gateway = GatewayProcessManager::new(nginx_bin, cfg.gateway_conf.clone());
        let runner = SpecSyncRunner::new_with_shm_path(cfg, gateway, None, shm_path.clone());

        let spec1 = r#"{
            "version": 5,
            "generation": 1,
            "upstreams": [{"name":"pool_v1","servers":[{"addr":"127.0.0.1:9001","weight":1}]}]
        }"#;
        runner.apply_spec_content(spec1, "").await.unwrap();

        // Enable reload failure for spec2.
        fs::write(&marker, b"1").unwrap();
        let spec2 = r#"{
            "version": 5,
            "generation": 2,
            "upstreams": [{"name":"pool_v2","servers":[{"addr":"127.0.0.1:9002","weight":1}]}]
        }"#;
        let err = runner.apply_spec_content(spec2, "").await.unwrap_err();
        assert!(err.contains("reload"));

        // Both disk upstream config AND SHM active generation must be rolled back to generation 1 / pool_v1.
        let up_disk = fs::read_to_string(policy_dir.join("active-upstreams.conf")).unwrap();
        assert!(
            up_disk.contains("pool_v1") && !up_disk.contains("pool_v2"),
            "failed reload must rollback disk configs back to pool_v1: {up_disk}"
        );
        let mut reader = BundleShmReader::new(shm_path.to_str().unwrap()).unwrap();
        let mut raw = Vec::new();
        match reader.try_read_into(&mut raw) {
            ShmReadStatus::Updated { generation, .. } => {
                assert_eq!(generation, 1, "failed reload must rollback SHM generation to 1");
            }
            other => panic!("unexpected shm read status after rollback: {other:?}"),
        }

        let _ = fs::remove_dir_all(base);
    }
}
