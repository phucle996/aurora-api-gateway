use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::EtpInstance;
use aurora_etp::otlp::{OtlpConn, OtlpEtpConfig, OtlpProtocol};
use bytes::BytesMut;
use http::header::{HeaderMap, HeaderName, HeaderValue};

use crate::background::wire::{
    GrpcOutcome, Http1Outcome, exchange_http1, frame_grpc_payload, send_unary_grpc,
    validate_http_header_pair,
};
use crate::error::PluginError;

const OTLP_LOGS_GRPC_PATH: &str = "/opentelemetry.proto.collector.logs.v1.LogsService/Export";

pub(super) enum OtlpLogsWireTemplate {
    Http { prefix: Vec<u8> },
    Grpc { uri: http::Uri, headers: HeaderMap },
}

pub(super) fn bake_wire_template(
    etp_cfg: &OtlpEtpConfig,
) -> Result<OtlpLogsWireTemplate, PluginError> {
    match etp_cfg.protocol {
        OtlpProtocol::HttpJson | OtlpProtocol::HttpProtobuf => {
            let base = etp_cfg.base_path.trim_end_matches('/');
            let path = if base.ends_with("/v1/logs") {
                base.to_string()
            } else {
                format!("{base}/v1/logs")
            };
            let content_type = if matches!(etp_cfg.protocol, OtlpProtocol::HttpJson) {
                "application/json"
            } else {
                "application/x-protobuf"
            };

            let mut extra = String::new();
            for (k, v) in &etp_cfg.headers {
                validate_http_header_pair(k, v, "OTLP Logs")?;
                extra.push_str(k);
                extra.push_str(": ");
                extra.push_str(v);
                extra.push_str("\r\n");
            }
            let prefix = format!(
                "POST {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: {content_type}\r\n\
                 {extra}Connection: keep-alive\r\nContent-Length: ",
                etp_cfg.host_header,
            )
            .into_bytes();
            Ok(OtlpLogsWireTemplate::Http { prefix })
        }
        OtlpProtocol::Grpc => {
            let uri = http::Uri::builder()
                .scheme(etp_cfg.http_scheme.as_str())
                .authority(etp_cfg.host_header.as_str())
                .path_and_query(OTLP_LOGS_GRPC_PATH)
                .build()
                .map_err(|e| PluginError::Config(format!("Invalid OTLP Logs gRPC URI: {e}")))?;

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
            for (k, v) in &etp_cfg.headers {
                let name = HeaderName::from_bytes(k.as_bytes()).map_err(|e| {
                    PluginError::Config(format!("Invalid OTLP custom header name '{k}': {e}"))
                })?;
                let val = HeaderValue::from_str(v).map_err(|e| {
                    PluginError::Config(format!("Invalid OTLP custom header '{k}' value: {e}"))
                })?;
                headers.insert(name, val);
            }
            Ok(OtlpLogsWireTemplate::Grpc { uri, headers })
        }
    }
}

pub(super) async fn push_logs(
    etp: &Arc<EtpInstance>,
    template: &OtlpLogsWireTemplate,
    head_buf: &mut Vec<u8>,
    payload: &[u8],
    resp_buf: &mut Vec<u8>,
    grpc_buf: &mut BytesMut,
    request_timeout: Duration,
) -> Result<(), PluginError> {
    let mut etp_lease = etp
        .acquire()
        .await
        .map_err(|e| PluginError::Http(format!("OTLP Logs ETP acquire failed: {e}")))?;
    let lease = etp_lease.otlp()?;

    match template {
        OtlpLogsWireTemplate::Http { prefix } => {
            head_buf.clear();
            head_buf.extend_from_slice(prefix);
            aurora_engine::lut::decimal::fast_write_u64(head_buf, payload.len() as u64);
            head_buf.extend_from_slice(b"\r\n\r\n");

            for attempt in 0..2 {
                let OtlpConn::Http(ref mut stream) = **lease else {
                    return Err(PluginError::Config(
                        "OTLP ETP connection kind mismatch (expected HTTP)".into(),
                    ));
                };

                match exchange_http1(
                    stream,
                    head_buf,
                    payload,
                    resp_buf,
                    request_timeout,
                    "OTLP Logs",
                    |_, _| {},
                )
                .await
                {
                    Http1Outcome::Response {
                        status,
                        close_after,
                    } => {
                        if (200..300).contains(&status) {
                            if close_after {
                                lease.recreate_in_background();
                            }
                            return Ok(());
                        }
                        if close_after || status >= 500 || status == 429 {
                            lease.recreate_in_background();
                        }
                        return Err(PluginError::Http(format!(
                            "OTLP Logs collector returned HTTP {status}"
                        )));
                    }
                    Http1Outcome::RetryableIo(err) if attempt == 0 => {
                        if let Err(rec_err) = lease.reconnect().await {
                            lease.recreate_in_background();
                            return Err(PluginError::Io(Error::new(
                                err.kind(),
                                format!("OTLP Logs reconnect failed: {rec_err}"),
                            )));
                        }
                    }
                    Http1Outcome::RetryableIo(err) => {
                        lease.recreate_in_background();
                        return Err(PluginError::Io(err));
                    }
                    Http1Outcome::Protocol(msg) => {
                        lease.recreate_in_background();
                        return Err(PluginError::Http(msg));
                    }
                    Http1Outcome::Timeout => {
                        lease.recreate_in_background();
                        return Err(PluginError::Io(Error::new(
                            ErrorKind::TimedOut,
                            format!(
                                "OTLP Logs request timed out after {} ms",
                                request_timeout.as_millis()
                            ),
                        )));
                    }
                }
            }

            lease.recreate_in_background();
            Err(PluginError::Http(
                "OTLP Logs HTTP export failed after reconnect retry".into(),
            ))
        }
        OtlpLogsWireTemplate::Grpc { uri, headers } => {
            let frame_bytes = frame_grpc_payload(grpc_buf, payload, "OTLP Logs")?;

            for attempt in 0..2 {
                let OtlpConn::Grpc(ref mut send_req) = **lease else {
                    return Err(PluginError::Config(
                        "OTLP ETP connection kind mismatch (expected gRPC)".into(),
                    ));
                };

                match send_unary_grpc(
                    send_req,
                    uri,
                    headers,
                    frame_bytes.clone(),
                    request_timeout,
                    "OTLP Logs",
                )
                .await
                {
                    GrpcOutcome::Ok => return Ok(()),
                    GrpcOutcome::Transport(msg) if attempt == 0 => {
                        if let Err(err) = lease.reconnect().await {
                            lease.recreate_in_background();
                            return Err(PluginError::Http(format!(
                                "OTLP Logs gRPC reconnect failed after {msg}: {err}"
                            )));
                        }
                    }
                    GrpcOutcome::Transport(msg) => {
                        lease.recreate_in_background();
                        return Err(PluginError::Http(format!(
                            "OTLP Logs gRPC transport error: {msg}"
                        )));
                    }
                    GrpcOutcome::Rejected {
                        http_status_5xx,
                        msg,
                    } => {
                        if http_status_5xx {
                            lease.recreate_in_background();
                        }
                        return Err(PluginError::Http(msg));
                    }
                    GrpcOutcome::Timeout => {
                        lease.recreate_in_background();
                        return Err(PluginError::Io(Error::new(
                            ErrorKind::TimedOut,
                            format!(
                                "OTLP Logs gRPC request timed out after {} ms",
                                request_timeout.as_millis()
                            ),
                        )));
                    }
                }
            }

            lease.recreate_in_background();
            Err(PluginError::Http(
                "OTLP Logs gRPC export failed after reconnect retry".into(),
            ))
        }
    }
}
