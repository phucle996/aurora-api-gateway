//! Health & Readiness Probe Background Plugin Submodule (`health_probe`).

pub mod plugin;
pub mod response;
pub mod state;

pub use plugin::{HealthProbeConfig, HealthProbePlugin, WorkerHeartbeats};
pub use state::HealthState;

pub mod validation;
