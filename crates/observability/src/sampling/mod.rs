//! Zero-hash hot-path head-based telemetry sampling policies for unified Log + Trace emission.

pub mod state;
pub mod telemetry;

pub use telemetry::TelemetrySampling;
