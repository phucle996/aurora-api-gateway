//! In-memory TLS Config Builder (`aurora_engine::tls`).

pub mod client;
pub mod error;
pub mod pem;
pub mod server;
pub mod version;

pub use client::{ClientTlsConfig, InsecureCertVerifier};
pub use error::TlsError;
pub use server::{ServerTlsConfig, SniResolver, TlsServerParams};
pub use version::resolve_protocol_versions;
