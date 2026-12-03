use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::EtpInstance;
use aurora_etp::loki::{LokiConn, LokiEtpConfig, LokiProtocol};
use bytes::BytesMut;
use http::header::{HeaderMap, HeaderName, HeaderValue};

use crate::background::wire::{
    GrpcOutcome, Http1Outcome, encode_basic_auth, exchange_http1, frame_grpc_payload,
    send_unary_grpc, validate_http_header_pair,
};
use crate::error::PluginError;

const LOKI_GRPC_PATH: &str = "/logproto.Pusher/Push";

pub(super) enum LokiWireTemplate {
    Http { prefix: Box<[u8]> },
    Grpc { uri: http::Uri, headers: HeaderMap },
}

fn encode_auth_header_value(etp_cfg: &LokiEtpConfig) -> Option<String> {
    if let Some(token) = &etp_cfg.bearer_token {
        Some(format!("Bearer {token}"))
    } else {
        etp_cfg
            .basic_auth
            .as_ref()
            .map(|basic| format!("Basic {}", encode_basic_auth(basic)))
    }
}

pub(super) fn bake_wire_template(
    etp_cfg: &LokiEtpConfig,
) -> Result<LokiWireTemplate, PluginError> {
    let auth_val = encode_auth_header_value(etp_cfg);

    match etp_cfg.protocol {
        LokiProtocol::Http => {
            let base = etp_cfg.base_path.trim_end_matches('/');
            let path = if base.ends_with("/loki/api/v1/push") {
                base.to_string()
            } else {
                format!("{base}/loki/api/v1/push")
            };
            let mut extra = String::new();
            if let Some(tid) = &etp_cfg.tenant_id {
                validate_http_header_pair("X-Scope-OrgID", tid, "Loki")?;
                extra.push_str("X-Scope-OrgID: ");
                extra.push_str(tid);
                extra.push_str("\r\n");
            }
            if let Some(auth) = &auth_val {
                validate_http_header_pair("Authorization", auth, "Loki")?;
                extra.push_str("Authorization: ");
                extra.push_str(auth);
                extra.push_str("\r\n");
            }
            for (k, v) in &etp_cfg.custom_headers {
                validate_http_header_pair(k, v, "Loki")?;
                extra.push_str(k);
                extra.push_str(": ");
                extra.push_str(v);
                extra.push_str("\r\n");
            }
            let prefix = format!(
                "POST {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\n\
                 {extra}Connection: keep-alive\r\nContent-Length: ",
                etp_cfg.host_header,
            )
            .into_bytes()
            .into_boxed_slice();
            Ok(LokiWireTemplate::Http { prefix })
        }
        LokiProtocol::Grpc => {
            let uri = http::Uri::builder()
                .scheme(etp_cfg.http_scheme.as_str())
                .authority(etp_cfg.host_header.as_str())
                .path_and_query(LOKI_GRPC_PATH)
                .build()
                .map_err(|e| PluginError::Config(format!("Invalid Loki gRPC URI: {e}")))?;

            let mut headers = HeaderMap::new();
            headers.insert(
                http::header::CONTENT_TYPE,
                HeaderValue::from_static("application/grpc"),
            );
            headers.insert(http::header::TE, HeaderValue::from_static("trailers"));
            headers.insert(
                http::header::USER_AGENT,
                HeaderValue::from_static("aurora-edge/0.1.0"),
            );
            if let Some(tid) = &etp_cfg.tenant_id {
                let val = HeaderValue::from_str(tid).map_err(|e| {
                    PluginError::Config(format!("Invalid Loki X-Scope-OrgID header value: {e}"))
                })?;
                headers.insert(HeaderName::from_static("x-scope-orgid"), val);
            }
            if let Some(auth) = &auth_val {
                let val = HeaderValue::from_str(auth).map_err(|e| {
                    PluginError::Config(format!("Invalid Loki Authorization header: {e}"))
                })?;
                headers.insert(http::header::AUTHORIZATION, val);
            }
            for (k, v) in &etp_cfg.custom_headers {
                let name = HeaderName::from_bytes(k.as_bytes()).map_err(|e| {
                    PluginError::Config(format!("Invalid Loki custom header name '{k}': {e}"))
                })?;
                let val = HeaderValue::from_str(v).map_err(|e| {
                    PluginError::Config(format!("Invalid Loki custom header '{k}' value: {e}"))
                })?;
                headers.insert(name, val);
            }
            Ok(LokiWireTemplate::Grpc { uri, headers })
        }
    }
}

pub(super) async fn push_logs(
    etp: &Arc<EtpInstance>,
    template: &LokiWireTemplate,
    head_buf: &mut Vec<u8>,
    payload: &[u8],
    resp_buf: &mut Vec<u8>,
    grpc_buf: &mut BytesMut,
    request_timeout: Duration,
) -> Result<(), PluginError> {
    let mut etp_lease = etp
        .acquire()
        .await
        .map_err(|e| PluginError::Http(format!("Loki ETP acquire failed: {e}")))?;
    let lease = etp_lease.loki()?;

    match template {
        LokiWireTemplate::Http { prefix } => {
            head_buf.clear();
            head_buf.extend_from_slice(prefix);
            aurora_engine::lut::decimal::fast_write_u64(head_buf, payload.len() as u64);
            head_buf.extend_from_slice(b"\r\n\r\n");

            for attempt in 0..2 {
                let LokiConn::Http(ref mut stream) = **lease else {
                    return Err(PluginError::Config(
                        "Loki ETP connection kind mismatch (expected HTTP)".into(),
                    ));
                };

                match exchange_http1(
                    stream,
                    head_buf,
                    payload,
                    resp_buf,
                    request_timeout,
                    "Loki",
                    |_, _| {},
                )
                .await
                {
                    Http1Outcome::Response {
                        status,
                        close_after,
                    } => {
                        if close_after || status >= 500 {
                            lease.recreate_in_background();
                        }
                        if (200..300).contains(&status) {
                            return Ok(());
                        }
                        return Err(PluginError::Http(format!(
                            "Loki HTTP push returned status {status}"
                        )));
                    }
                    Http1Outcome::RetryableIo(_) if attempt == 0 => {
                        if let Err(err) = lease.reconnect().await {
                            lease.recreate_in_background();
                            return Err(PluginError::Io(Error::other(err.to_string())));
                        }
                    }
                    Http1Outcome::RetryableIo(err) => {
                        lease.recreate_in_background();
                        return Err(PluginError::Http(format!("Loki HTTP push failed: {err}")));
                    }
                    Http1Outcome::Protocol(msg) => {
                        lease.recreate_in_background();
                        return Err(PluginError::Http(format!("Loki HTTP push failed: {msg}")));
                    }
                    Http1Outcome::Timeout => {
                        lease.recreate_in_background();
                        return Err(PluginError::Io(Error::new(
                            ErrorKind::TimedOut,
                            "Loki HTTP push request timed out",
                        )));
                    }
                }
            }
            Err(PluginError::Http("Loki HTTP push retries exhausted".into()))
        }
        LokiWireTemplate::Grpc { uri, headers } => {
            let frame_bytes = frame_grpc_payload(grpc_buf, payload, "Loki")?;

            for attempt in 0..2 {
                let LokiConn::Grpc(ref mut send_req) = **lease else {
                    return Err(PluginError::Config(
                        "Loki ETP connection kind mismatch (expected gRPC)".into(),
                    ));
                };

                match send_unary_grpc(
                    send_req,
                    uri,
                    headers,
                    frame_bytes.clone(),
                    request_timeout,
                    "Loki",
                )
                .await
                {
                    GrpcOutcome::Ok => return Ok(()),
                    GrpcOutcome::Rejected {
                        http_status_5xx,
                        msg,
                    } => {
                        if http_status_5xx {
                            lease.recreate_in_background();
                        }
                        return Err(PluginError::Http(msg));
                    }
                    GrpcOutcome::Transport(err_msg) => {
                        if attempt == 0 {
                            if let Err(err) = lease.reconnect().await {
                                lease.recreate_in_background();
                                return Err(PluginError::Http(err.to_string()));
                            }
                            continue;
                        }
                        lease.recreate_in_background();
                        return Err(PluginError::Http(err_msg));
                    }
                    GrpcOutcome::Timeout => {
                        lease.recreate_in_background();
                        return Err(PluginError::Io(Error::new(
                            ErrorKind::TimedOut,
                            "Loki gRPC push timed out",
                        )));
                    }
                }
            }
            Err(PluginError::Http("Loki gRPC push retries exhausted".into()))
        }
    }
}
