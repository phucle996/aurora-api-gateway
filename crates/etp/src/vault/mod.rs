//! HashiCorp Vault / OpenBao External Third-Party (`aurora-etp::vault`) pool and session auth.
//!
//! ```text
//!   EtpEntryConfig (kind == EtpKind::Vault) ──► VaultEtpConfig ──► VaultEtp
//!         │
//!         ├─► warm() / acquire() -> VaultLease (&mut VaultStream)
//!         └─► resolve_token()    -> StaticToken | AppRole auto-login & renew
//! ```

pub mod config;
pub mod connect;
pub mod lease;
pub mod pool;

pub use config::{VaultAuthConfig, VaultEtpConfig};
pub use connect::VaultStream;
pub use lease::VaultLease;
pub use pool::VaultEtp;

