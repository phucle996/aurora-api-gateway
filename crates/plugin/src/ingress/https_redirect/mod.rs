//! `https_redirect` ingress plugin module.

pub mod config;
pub mod plugin;
pub mod validation;

pub use config::HttpsRedirectConfig;
pub use plugin::HttpsRedirectPlugin;
