//! Request Termination Ingress Plugin (`request_termination`).
//!
//! Short-circuits matched HTTP routes with a pre-compiled synthetic [`aurora_engine::L7Response`].

pub mod config;
pub mod plugin;
pub mod validation;

pub use config::RequestTerminationConfig;
pub use plugin::RequestTerminationPlugin;
