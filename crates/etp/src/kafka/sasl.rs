use std::io::ErrorKind;
use std::time::Duration;

use crate::error::EtpError;
use crate::kafka::config::{KafkaEtpConfig, KafkaSaslMechanism};
use crate::transport::EtpStream;

const API_KEY_SASL_HANDSHAKE: i16 = 17;
const API_VERSION_SASL_HANDSHAKE: i16 = 1;
const API_KEY_SASL_AUTHENTICATE: i16 = 36;
const API_VERSION_SASL_AUTHENTICATE: i16 = 1;

pub(crate) struct KafkaSaslAuth {
    mechanism: KafkaSaslMechanism,
    handshake_frame: Option<Box<[u8]>>,
    plain_auth_frame: Option<Box<[u8]>>,
}

impl KafkaSaslAuth {
    pub(crate) fn new(config: &KafkaEtpConfig) -> Result<Self, EtpError> {
        let (handshake_frame, plain_auth_frame) = match config.sasl_mechanism {
            KafkaSaslMechanism::None => (None, None),
            KafkaSaslMechanism::Plain => (
                Some(encode_sasl_handshake_frame(
                    &config.client_id,
                    config.sasl_mechanism.as_str(),
                )),
                Some(encode_sasl_plain_auth_frame(
                    &config.client_id,
                    &config.sasl_username,
                    &config.sasl_password,
                )),
            ),
            KafkaSaslMechanism::ScramSha256 | KafkaSaslMechanism::ScramSha512 => {
                return Err(EtpError::Config(format!(
                    "Kafka ETP '{}': SASL mechanism '{}' requires SCRAM challenge-response (unsupported in connect handshake; use 'none', 'plain', or TLS client auth)",
                    config.id,
                    config.sasl_mechanism.as_str()
                )));
            }
        };
        Ok(Self {
            mechanism: config.sasl_mechanism,
            handshake_frame,
            plain_auth_frame,
        })
    }

    pub(crate) async fn authenticate(
        &self,
        stream: &mut EtpStream,
        id: &str,
        username: &str,
        timeout: Duration,
    ) -> Result<(), EtpError> {
        let Some(ref handshake_frame) = self.handshake_frame else {
            return Ok(());
        };

        let exchange = async {
            stream.write_all(handshake_frame).await?;
            stream.flush().await?;
            let handshake_err = read_sasl_frame_error_code(stream).await?;
            if handshake_err != 0 {
                return Err(EtpError::Config(format!(
                    "Kafka ETP '{id}' SaslHandshake rejected mechanism '{}' with error code {handshake_err}",
                    self.mechanism.as_str()
                )));
            }

            match self.mechanism {
                KafkaSaslMechanism::Plain => {
                    let Some(ref auth_frame) = self.plain_auth_frame else {
                        return Err(EtpError::Config(format!(
                            "Kafka ETP '{id}' SASL/PLAIN frame not initialized"
                        )));
                    };
                    stream.write_all(auth_frame).await?;
                    stream.flush().await?;
                    let auth_err = read_sasl_frame_error_code(stream).await?;
                    if auth_err != 0 {
                        return Err(EtpError::Config(format!(
                            "Kafka ETP '{id}' SASL/PLAIN authentication failed for user '{username}' with error code {auth_err}"
                        )));
                    }
                    Ok(())
                }
                KafkaSaslMechanism::ScramSha256 | KafkaSaslMechanism::ScramSha512 => {
                    Err(EtpError::Config(format!(
                        "Kafka ETP '{id}': SASL mechanism '{}' is unsupported",
                        self.mechanism.as_str()
                    )))
                }
                KafkaSaslMechanism::None => Ok(()),
            }
        };

        let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
        match tokio::time::timeout(timeout, exchange).await {
            Ok(res) => res,
            Err(_) => Err(EtpError::Timeout {
                id: id.to_string(),
                timeout_ms,
            }),
        }
    }
}

fn encode_sasl_handshake_frame(client_id: &str, mechanism: &str) -> Box<[u8]> {
    let body_len = 2 + 2 + 4 + 2 + client_id.len() + 2 + mechanism.len();
    let mut frame = Vec::with_capacity(4 + body_len);
    frame.extend_from_slice(&(body_len as i32).to_be_bytes());
    frame.extend_from_slice(&API_KEY_SASL_HANDSHAKE.to_be_bytes());
    frame.extend_from_slice(&API_VERSION_SASL_HANDSHAKE.to_be_bytes());
    frame.extend_from_slice(&1i32.to_be_bytes());
    frame.extend_from_slice(&(client_id.len() as i16).to_be_bytes());
    frame.extend_from_slice(client_id.as_bytes());
    frame.extend_from_slice(&(mechanism.len() as i16).to_be_bytes());
    frame.extend_from_slice(mechanism.as_bytes());
    frame.into_boxed_slice()
}

fn encode_sasl_plain_auth_frame(
    client_id: &str,
    username: &str,
    password: &str,
) -> Box<[u8]> {
    let auth_len = 2 + username.len() + password.len();
    let body_len = 2 + 2 + 4 + 2 + client_id.len() + 4 + auth_len;
    let mut frame = Vec::with_capacity(4 + body_len);
    frame.extend_from_slice(&(body_len as i32).to_be_bytes());
    frame.extend_from_slice(&API_KEY_SASL_AUTHENTICATE.to_be_bytes());
    frame.extend_from_slice(&API_VERSION_SASL_AUTHENTICATE.to_be_bytes());
    frame.extend_from_slice(&2i32.to_be_bytes());
    frame.extend_from_slice(&(client_id.len() as i16).to_be_bytes());
    frame.extend_from_slice(client_id.as_bytes());
    frame.extend_from_slice(&(auth_len as i32).to_be_bytes());
    frame.push(0);
    frame.extend_from_slice(username.as_bytes());
    frame.push(0);
    frame.extend_from_slice(password.as_bytes());
    frame.into_boxed_slice()
}

async fn read_sasl_frame_error_code(stream: &mut EtpStream) -> Result<i16, EtpError> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await?;
    let frame_len = i32::from_be_bytes(len_buf);
    if !(6..=16 * 1024 * 1024).contains(&frame_len) {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            format!("Invalid Kafka SASL response frame length: {frame_len}"),
        )
        .into());
    }
    let mut payload = vec![0u8; frame_len as usize];
    stream.read_exact(&mut payload).await?;
    let Some(code_bytes) = payload.get(4..6) else {
        return Err(std::io::Error::new(
            ErrorKind::UnexpectedEof,
            "Truncated Kafka SASL response payload",
        )
        .into());
    };
    Ok(i16::from_be_bytes([code_bytes[0], code_bytes[1]]))
}
