use clap::{Parser, ValueEnum};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
#[value(rename_all = "lowercase")]
pub enum WorkerMode {
    /// Sync bundle JSON from Go Control Plane via gRPC.
    #[default]
    #[value(name = "control-plane")]
    ControlPlane,
    /// Run standalone without Control Plane by watching a local JSON spec file.
    #[value(name = "local")]
    Local,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
#[value(rename_all = "lowercase")]
pub enum GrpcTlsMode {
    #[default]
    Plaintext,
    Tls,
    Mtls,
}

#[derive(Parser, Debug, Clone)]
#[command(
    name = "aurora-control-worker",
    about = "Aurora API Gateway Dataplane v5 Control Worker (Local & Control-Plane Modes)"
)]
pub struct Config {
    #[arg(long, env = "WORKER_MODE", default_value = "control-plane")]
    pub mode: WorkerMode,

    /// Path to standalone JSON bundle file used in `--mode local`.
    #[arg(long, env = "LOCAL_SPEC_FILE")]
    pub spec_file: Option<PathBuf>,

    /// Apply once and exit cleanly instead of running the background sync loop.
    #[arg(long, env = "WORKER_ONCE", default_value_t = false)]
    pub once: bool,

    /// Local file poll interval in milliseconds when `--mode local`.
    #[arg(long, env = "LOCAL_WATCH_MS", default_value_t = 500)]
    pub watch_ms: u64,

    #[arg(long, env = "CONTROLLER_URL", default_value = "")]
    pub controller_url: String,

    #[arg(long, env = "HOSTNAME", default_value = "")]
    pub hostname: String,

    #[arg(long, env = "AUTH_TOKEN", default_value = "")]
    pub auth_token: String,

    #[arg(long, env = "GATEWAY_BIN", value_parser = parse_optional_path, default_value = "")]
    pub gateway_bin: PathBuf,

    #[arg(long, env = "GATEWAY_CONF", default_value = "/etc/nginx/nginx.conf")]
    pub gateway_conf: PathBuf,

    #[arg(long, env = "POLICY_DIR", default_value = "/var/lib/aurora-policy")]
    pub policy_dir: PathBuf,

    #[arg(long, env = "ROUTING_DIR", default_value = "/var/lib/aurora-routing")]
    pub routing_dir: PathBuf,

    #[arg(long, env = "SYNC_INTERVAL", default_value_t = 3)]
    pub sync_interval_secs: u64,

    #[arg(long, env = "GRPC_URL")]
    pub grpc_url: Option<String>,

    #[arg(long, env = "GRPC_TLS_MODE", default_value = "plaintext")]
    pub grpc_tls_mode: GrpcTlsMode,

    #[arg(long, env = "GRPC_CA_CERT")]
    pub grpc_ca_cert: Option<PathBuf>,

    #[arg(long, env = "GRPC_CLIENT_CERT")]
    pub grpc_client_cert: Option<PathBuf>,

    #[arg(long, env = "GRPC_CLIENT_KEY")]
    pub grpc_client_key: Option<PathBuf>,

    #[arg(long, env = "GRPC_TLS_DOMAIN")]
    pub grpc_tls_domain: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: WorkerMode::ControlPlane,
            spec_file: None,
            once: false,
            watch_ms: 500,
            controller_url: String::new(),
            hostname: String::new(),
            auth_token: String::new(),
            gateway_bin: PathBuf::new(),
            gateway_conf: PathBuf::from("/etc/nginx/nginx.conf"),
            policy_dir: PathBuf::from("/var/lib/aurora-policy"),
            routing_dir: PathBuf::from("/var/lib/aurora-routing"),
            sync_interval_secs: 3,
            grpc_url: None,
            grpc_tls_mode: GrpcTlsMode::Plaintext,
            grpc_ca_cert: None,
            grpc_client_cert: None,
            grpc_client_key: None,
            grpc_tls_domain: None,
        }
    }
}

fn parse_optional_path(s: &str) -> Result<PathBuf, std::convert::Infallible> {
    Ok(PathBuf::from(s.trim()))
}

fn get_system_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    let res = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if res == 0 {
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        std::str::from_utf8(&buf[..len]).ok().map(|s| s.to_string())
    } else {
        None
    }
}

impl Config {
    pub fn load() -> Self {
        let mut config = Self::parse();
        if config.hostname.trim().is_empty() {
            config.hostname = Self::resolve_hostname();
        }
        config.validate();
        config
    }

    pub fn effective_spec_file(&self) -> PathBuf {
        self.spec_file
            .clone()
            .unwrap_or_else(|| self.policy_dir.join("node-spec.json"))
    }

    pub fn resolve_hostname() -> String {
        if let Ok(val) = std::env::var("HOSTNAME") {
            let trimmed = val.trim();
            if !trimmed.is_empty() && trimmed != "localhost" {
                return trimmed.to_string();
            }
        }
        if let Some(host) = get_system_hostname() {
            let trimmed = host.trim();
            if !trimmed.is_empty() && trimmed != "localhost" {
                return trimmed.to_string();
            }
        }
        format!("gateway-{}", uuid::Uuid::new_v4().simple())
    }

    pub fn hostname(&self) -> &str {
        &self.hostname
    }

    pub fn grpc_endpoint(&self) -> String {
        let mut ep = if let Some(ref url) = self.grpc_url
            && !url.trim().is_empty()
        {
            url.trim().to_string()
        } else {
            replace_controller_port(self.controller_url.trim().trim_end_matches('/'), 9090)
        };

        if self.grpc_tls_mode != GrpcTlsMode::Plaintext {
            if let Some(rest) = ep.strip_prefix("http://") {
                ep = format!("https://{rest}");
            } else if !ep.starts_with("https://") {
                ep = format!("https://{ep}");
            }
        }

        ep
    }

    pub fn validate(&self) {
        if self.hostname.trim().is_empty() {
            panic!("FATAL: HOSTNAME is missing or empty.");
        }
        if self.policy_dir.as_os_str().is_empty() {
            panic!("FATAL: POLICY_DIR is missing or empty.");
        }
        if self.routing_dir.as_os_str().is_empty() {
            panic!("FATAL: ROUTING_DIR is missing or empty.");
        }

        if self.mode == WorkerMode::ControlPlane {
            if self.controller_url.trim().is_empty() && self.grpc_url.as_deref().unwrap_or("").trim().is_empty() {
                panic!(
                    "FATAL: CONTROLLER_URL or GRPC_URL is required in control-plane mode."
                );
            }
            if self.auth_token.trim().is_empty() {
                panic!("FATAL: AUTH_TOKEN is required in control-plane mode.");
            }
        }

        match self.grpc_tls_mode {
            GrpcTlsMode::Plaintext => {}
            GrpcTlsMode::Tls => {
                if let Some(ref ca) = self.grpc_ca_cert {
                    assert!(
                        ca.exists(),
                        "FATAL: GRPC_CA_CERT file does not exist: {}",
                        ca.display()
                    );
                }
            }
            GrpcTlsMode::Mtls => {
                let cert = self.grpc_client_cert.as_ref().unwrap_or_else(|| {
                    panic!("FATAL: GRPC_CLIENT_CERT is required when GRPC_TLS_MODE is mtls");
                });
                assert!(cert.exists(), "FATAL: GRPC_CLIENT_CERT does not exist");
                let key = self.grpc_client_key.as_ref().unwrap_or_else(|| {
                    panic!("FATAL: GRPC_CLIENT_KEY is required when GRPC_TLS_MODE is mtls");
                });
                assert!(key.exists(), "FATAL: GRPC_CLIENT_KEY does not exist");
            }
        }
    }
}

fn replace_controller_port(base: &str, port: u16) -> String {
    let (scheme, authority) = match base.split_once("://") {
        Some((s, rest)) => (Some(s), rest),
        None => (None, base),
    };
    let host_without_port = if authority.starts_with('[') {
        if let Some(close) = authority.find(']') {
            &authority[..=close]
        } else {
            authority
        }
    } else if authority.parse::<std::net::Ipv6Addr>().is_ok() {
        return match scheme {
            Some(s) => format!("{s}://[{authority}]:{port}"),
            None => format!("[{authority}]:{port}"),
        };
    } else if let Some(colon) = authority.rfind(':')
        && authority[colon + 1..].chars().all(|c| c.is_ascii_digit())
    {
        &authority[..colon]
    } else {
        authority
    };
    match scheme {
        Some(s) => format!("{s}://{host_without_port}:{port}"),
        None => format!("{host_without_port}:{port}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_local_mode_works_without_control_plane_credentials() {
        let cfg = Config::try_parse_from([
            "aurora-control-worker",
            "--mode",
            "local",
            "--spec-file",
            "/etc/aurora/dataplane.json",
            "--hostname",
            "standalone-01",
            "--once",
        ])
        .expect("parse local mode");

        assert_eq!(cfg.mode, WorkerMode::Local);
        assert!(cfg.once);
        assert_eq!(
            cfg.effective_spec_file(),
            PathBuf::from("/etc/aurora/dataplane.json")
        );
        cfg.validate();
    }

    #[test]
    #[should_panic(expected = "CONTROLLER_URL or GRPC_URL is required")]
    fn test_control_plane_mode_requires_controller_endpoint() {
        let cfg = Config {
            mode: WorkerMode::ControlPlane,
            hostname: "gateway-01".to_string(),
            auth_token: "token".to_string(),
            ..Default::default()
        };
        cfg.validate();
    }
}
