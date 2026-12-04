use aurora_engine::{Action, L7Request};

use crate::capability::{AccessLevel, PluginCapability, SupportedProtocols};
use crate::config::PluginConfig;
use crate::error::PluginError;
use crate::ingress::PreRoutePlugin;

use super::config::{ClientIpSource, IpFilterConfig, IpFilterMode, IpNetwork};
use super::engine::IpFilterEngine;
use super::stream::{IpPolicy, ParsedIp, evaluate_request};

#[derive(Debug, Clone)]
pub struct IpFilterPlugin {
    id: Box<str>,
    mode: IpFilterMode,
    client_ip_source: ClientIpSource,
    allow_engine: IpFilterEngine,
    deny_engine: IpFilterEngine,
    trusted_proxies: IpFilterEngine,
}

impl IpFilterPlugin {
    pub fn new(
        id: impl Into<String>,
        mode: IpFilterMode,
        allow_cidrs: Vec<IpNetwork>,
        deny_cidrs: Vec<IpNetwork>,
    ) -> Self {
        Self::with_config(
            id,
            IpFilterConfig {
                mode,
                allow_cidrs,
                deny_cidrs,
                client_ip_source: ClientIpSource::default(),
                trusted_proxies: Vec::new(),
            },
        )
    }

    pub fn with_config(id: impl Into<String>, config: IpFilterConfig) -> Self {
        Self {
            id: id.into().into_boxed_str(),
            mode: config.mode,
            client_ip_source: config.client_ip_source,
            allow_engine: IpFilterEngine::from_cidrs(&config.allow_cidrs),
            deny_engine: IpFilterEngine::from_cidrs(&config.deny_cidrs),
            trusted_proxies: IpFilterEngine::from_cidrs(&config.trusted_proxies),
        }
    }

    pub fn from_config(config: &PluginConfig) -> Result<Self, PluginError> {
        let cfg = super::validation::validate_ip_filter_config(&config.id, &config.config)?;

        let mode = match cfg.mode.as_str() {
            "allow" => IpFilterMode::AllowList,
            "deny" => IpFilterMode::DenyList,
            other => {
                return Err(PluginError::Config(format!(
                    "Plugin '{}': unsupported mode '{other}'",
                    config.id
                )));
            }
        };

        let client_ip_source = match cfg.client_ip_source.as_str() {
            "peer_ip" => ClientIpSource::PeerIp,
            "x_real_ip" => ClientIpSource::XRealIp,
            "x_forwarded_for" => ClientIpSource::XForwardedFor,
            other => {
                return Err(PluginError::Config(format!(
                    "Plugin '{}': unsupported client_ip_source '{other}'",
                    config.id
                )));
            }
        };

        let parse_all = |list: &[String], field: &str| -> Result<Vec<IpNetwork>, PluginError> {
            let mut out = Vec::with_capacity(list.len());
            for s in list {
                let net = IpNetwork::from_cidr(s).map_err(|e| {
                    PluginError::Config(format!("Plugin '{}' invalid {field} '{s}': {e}", config.id))
                })?;
                out.push(net);
            }
            Ok(out)
        };

        Ok(Self::with_config(
            &config.id,
            IpFilterConfig {
                mode,
                allow_cidrs: parse_all(&cfg.allow_cidrs, "allow_cidr")?,
                deny_cidrs: parse_all(&cfg.deny_cidrs, "deny_cidr")?,
                client_ip_source,
                trusted_proxies: parse_all(&cfg.trusted_proxies, "trusted_proxy")?,
            },
        ))
    }

    #[inline(always)]
    pub fn matches_allow(&self, ip: ParsedIp) -> bool {
        self.allow_engine.matches_ip(ip)
    }

    #[inline(always)]
    pub fn matches_deny(&self, ip: ParsedIp) -> bool {
        self.deny_engine.matches_ip(ip)
    }
}

impl PreRoutePlugin for IpFilterPlugin {
    #[inline(always)]
    fn id(&self) -> &str {
        &self.id
    }

    #[inline(always)]
    fn task_weight(&self) -> u8 {
        0
    }

    #[inline(always)]
    fn on_request(&self, req: &mut L7Request<'_>) -> Action {
        evaluate_request(
            req,
            &IpPolicy {
                mode: self.mode,
                source: self.client_ip_source,
                allow: &self.allow_engine,
                deny: &self.deny_engine,
                trusted: &self.trusted_proxies,
            },
        )
    }

    #[inline(always)]
    fn capability(&self) -> PluginCapability {
        PluginCapability::header_only(AccessLevel::Read)
    }

    #[inline(always)]
    fn supported_protocols(&self) -> SupportedProtocols {
        SupportedProtocols::ALL_L7
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_engine::lut::ip::parse_ip_u128;
    use aurora_engine::{HeaderView, HttpMethod, HttpVersion};
    use serde_json::json;

    fn make_req(peer: Option<&str>, xff: Option<&str>, real_ip: Option<&str>) -> L7Request<'static> {
        let mut req = L7Request::new(
            HttpMethod::Get,
            b"/api",
            HttpVersion::Http11,
            HeaderView::empty(),
            &[],
        );
        if let Some(p) = peer {
            req.state.client_ip = parse_ip_u128(p.as_bytes()).unwrap();
        }
        if let Some(x) = xff {
            req.headers.insert("x-forwarded-for", x.as_bytes());
        }
        if let Some(r) = real_ip {
            req.headers.insert("x-real-ip", r.as_bytes());
        }
        req
    }

    fn assert_blocked(req: &L7Request<'_>, action: Action) {
        assert!(matches!(action, Action::Respond(r) if r.status == 403));
        assert_eq!(req.headers.bypass_get("cache-control"), Some(b"no-store".as_slice()));
    }

    #[test]
    fn peer_and_trusted_proxy_modes() {
        let peer_plugin = IpFilterPlugin::from_config(&PluginConfig {
            id: "ip-peer".into(),
            kind: "ip_filter".into(),
            config: json!({
                "mode": "allow",
                "allow_cidrs": ["10.0.0.0/8"],
                "deny_cidrs": ["10.99.0.0/16"],
                "client_ip_source": "peer_ip"
            }),
        })
        .unwrap();

        let mut ok_peer = make_req(Some("10.1.2.3"), Some("203.0.113.9"), None);
        assert!(matches!(peer_plugin.on_request(&mut ok_peer), Action::Continue));

        let mut bad_peer = make_req(Some("10.99.1.1"), Some("10.1.2.3"), None);
        let act = peer_plugin.on_request(&mut bad_peer);
        assert_blocked(&bad_peer, act);

        let trusted_plugin = IpFilterPlugin::from_config(&PluginConfig {
            id: "ip-trusted".into(),
            kind: "ip_filter".into(),
            config: json!({
                "mode": "deny",
                "allow_cidrs": ["203.0.113.10/32"],
                "deny_cidrs": ["203.0.113.0/24"],
                "client_ip_source": "x_forwarded_for",
                "trusted_proxies": ["10.0.0.0/8"]
            }),
        })
        .unwrap();

        let mut spoofed_untrusted = make_req(Some("203.0.113.5"), Some("8.8.8.8"), None);
        let act = trusted_plugin.on_request(&mut spoofed_untrusted);
        assert_blocked(&spoofed_untrusted, act);

        let mut right_to_left = make_req(
            Some("10.0.0.1"),
            Some("8.8.8.8, 203.0.113.5, 10.0.0.2"),
            None,
        );
        let act = trusted_plugin.on_request(&mut right_to_left);
        assert_blocked(&right_to_left, act);

        let mut trusted_ok = make_req(
            Some("10.0.0.1"),
            Some("203.0.113.5, 203.0.113.10, 10.0.0.2"),
            None,
        );
        assert!(matches!(
            trusted_plugin.on_request(&mut trusted_ok),
            Action::Continue
        ));
    }

    #[test]
    fn explicit_header_no_cross_fallback_and_peer_fallback() {
        let plugin = IpFilterPlugin::from_config(&PluginConfig {
            id: "ip-xff".into(),
            kind: "ip_filter".into(),
            config: json!({
                "mode": "deny",
                "allow_cidrs": [],
                "deny_cidrs": ["203.0.113.0/24"],
                "client_ip_source": "x_forwarded_for"
            }),
        })
        .unwrap();

        let mut direct_blocked = make_req(Some("203.0.113.9"), None, Some("8.8.8.8"));
        let act = plugin.on_request(&mut direct_blocked);
        assert_blocked(&direct_blocked, act);

        let mut mapped_v6 = make_req(None, Some("::ffff:203.0.113.5"), None);
        let act = plugin.on_request(&mut mapped_v6);
        assert_blocked(&mapped_v6, act);

        let mut clean = make_req(Some("8.8.8.8"), None, None);
        assert!(matches!(plugin.on_request(&mut clean), Action::Continue));
    }
}
