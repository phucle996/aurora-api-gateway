use serde::{Deserialize, Serialize};

use crate::config::{
    EtpEntryConfig, EtpKind, EtpPoolSettings, EtpTransportSecurity, format_host_header,
    opt_trimmed_str, read_base_path, resolve_host_port,
};
use crate::error::EtpError;
use crate::tls::{CompiledTlsConfig, compile_tls_config};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClickHouseEtpConfig {
    pub id: String,
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub base_path: String,
    pub database: String,
    pub user: Option<String>,
    pub password: Option<String>,
    pub pool: EtpPoolSettings,
    pub tls: Option<CompiledTlsConfig>,
    #[serde(default)]
    pub seed_ip: Option<[u8; 16]>,
}

impl ClickHouseEtpConfig {
    pub fn compile(entry: &EtpEntryConfig) -> Result<Self, EtpError> {
        if entry.kind != EtpKind::ClickHouse {
            return Err(EtpError::KindMismatch {
                id: entry.id.clone(),
                expected: EtpKind::ClickHouse.as_str(),
                actual: entry.kind.as_str(),
            });
        }
        entry.validate()?;
        entry.require_security(&[
            EtpTransportSecurity::Plain,
            EtpTransportSecurity::Tls,
            EtpTransportSecurity::Mtls,
        ])?;

        let is_tls = entry.is_tls_transport();
        let default_port = if is_tls { 8443 } else { 8123 };
        let (host, port) = resolve_host_port(entry, default_port)?.ok_or_else(|| {
            EtpError::Config(format!(
                "ETP '{}' settings missing host/port target specification",
                entry.id
            ))
        })?;
        let obj = entry.settings.as_object().ok_or_else(|| {
            EtpError::Config(format!(
                "ClickHouse ETP '{}' settings must be an object",
                entry.id
            ))
        })?;

        let host_header = format_host_header(&host, port, is_tls);
        let base_path = read_base_path(obj, &entry.id)?;

        let database = opt_trimmed_str(obj, "database").unwrap_or_else(|| "default".to_string());
        if database.is_empty()
            || !database
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(EtpError::Config(format!(
                "ClickHouse ETP '{}' database '{database}' must be non-empty ASCII alphanumeric or '_'",
                entry.id
            )));
        }

        let user = opt_trimmed_str(obj, "user").or_else(|| opt_trimmed_str(obj, "username"));
        let password = obj
            .get("password")
            .or_else(|| obj.get("key"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let tls = compile_tls_config(&entry.id, &host, entry.effective_tls().as_ref(), &[])?;
        Ok(Self {
            id: entry.id.clone(),
            host,
            port,
            host_header,
            base_path,
            database,
            user,
            password,
            pool: entry.pool.clone(),
            tls,
            seed_ip: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_entry(settings: serde_json::Value) -> EtpEntryConfig {
        EtpEntryConfig {
            id: "ch-test".to_string(),
            kind: EtpKind::ClickHouse,
            security: EtpTransportSecurity::Plain,
            pool: EtpPoolSettings::default(),
            tls: None,
            settings,
        }
    }

    #[test]
    fn test_clickhouse_database_validation() {
        let default_cfg = ClickHouseEtpConfig::compile(&make_entry(json!({
            "host": "127.0.0.1"
        })))
        .expect("omitted database should default to 'default'");
        assert_eq!(default_cfg.database, "default");

        let valid_cfg = ClickHouseEtpConfig::compile(&make_entry(json!({
            "host": "127.0.0.1",
            "database": "aurora_analytics_01"
        })))
        .expect("alphanumeric + underscore database must succeed");
        assert_eq!(valid_cfg.database, "aurora_analytics_01");

        for bad_db in ["aurora-logs", "db; DROP TABLE x", "db.name", "db name", "a/b"] {
            let err = ClickHouseEtpConfig::compile(&make_entry(json!({
                "host": "127.0.0.1",
                "database": bad_db
            })))
            .expect_err("invalid database identifier must be rejected");
            assert!(matches!(err, EtpError::Config(_)), "unexpected err: {err:?}");
        }
    }
}
