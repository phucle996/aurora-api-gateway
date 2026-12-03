use thiserror::Error;

#[derive(Debug, Error)]
pub enum EtpError {
    #[error("ETP configuration error: {0}")]
    Config(String),

    #[error("ETP I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("ETP TLS error: {0}")]
    Tls(String),

    #[error("ETP pool '{id}' exhausted")]
    PoolExhausted { id: String },

    #[error("ETP '{id}' timed out after {timeout_ms}ms")]
    Timeout { id: String, timeout_ms: u64 },

    #[error("ETP '{id}' not found")]
    NotFound { id: String },

    #[error("ETP '{id}' kind mismatch: expected '{expected}', got '{actual}'")]
    KindMismatch {
        id: String,
        expected: &'static str,
        actual: &'static str,
    },
}
