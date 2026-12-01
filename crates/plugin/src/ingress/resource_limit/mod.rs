//! Ingress Resource Limit Submodule (`resource_limit`).

pub mod plugin;

pub use plugin::{ResourceLimitPlugin, ResourceLimits};

pub mod validation;
pub use validation::*;
