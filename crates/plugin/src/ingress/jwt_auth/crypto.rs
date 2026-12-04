use std::borrow::Cow;
use std::str::FromStr;

use aurora_engine::HeaderKey;
use base64::prelude::*;
use ring::hmac;
use ring::signature::{self, UnparsedPublicKey};
use serde::{Deserialize, Serialize};

use super::cache::ProjectedClaims;
use super::claims::{ClaimEvalPolicy, ClaimPath, eval_jwt_payload_streaming};
use super::store::{JwksKeyTable, hash_kid_salted};
use crate::error::PluginError;

pub const ALG_INVALID: u8 = 0x0F;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JwtAlgorithm {
    HS256 = 0,
    HS384 = 1,
    HS512 = 2,
    RS256 = 3,
    RS384 = 4,
    RS512 = 5,
    ES256 = 6,
    ES384 = 7,
    EdDSA = 8,
}

impl JwtAlgorithm {
    #[inline(always)]
    pub const fn to_u4(self) -> u8 {
        self as u8
    }

    #[inline(always)]
    pub const fn from_u4(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::HS256),
            1 => Some(Self::HS384),
            2 => Some(Self::HS512),
            3 => Some(Self::RS256),
            4 => Some(Self::RS384),
            5 => Some(Self::RS512),
            6 => Some(Self::ES256),
            7 => Some(Self::ES384),
            8 => Some(Self::EdDSA),
            _ => None,
        }
    }

    #[inline(always)]
    pub fn parse_alg_u4(s: &str) -> Option<u8> {
        match s {
            "HS256" => Some(0),
            "HS384" => Some(1),
            "HS512" => Some(2),
            "RS256" => Some(3),
            "RS384" => Some(4),
            "RS512" => Some(5),
            "ES256" => Some(6),
            "ES384" => Some(7),
            "EdDSA" => Some(8),
            _ => None,
        }
    }

    #[inline(always)]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::HS256 => "HS256",
            Self::HS384 => "HS384",
            Self::HS512 => "HS512",
            Self::RS256 => "RS256",
            Self::RS384 => "RS384",
            Self::RS512 => "RS512",
            Self::ES256 => "ES256",
            Self::ES384 => "ES384",
            Self::EdDSA => "EdDSA",
        }
    }

    #[inline(always)]
    pub const fn is_symmetric(&self) -> bool {
        matches!(self, Self::HS256 | Self::HS384 | Self::HS512)
    }

    #[inline(always)]
    pub const fn is_rsa(&self) -> bool {
        matches!(self, Self::RS256 | Self::RS384 | Self::RS512)
    }
}

impl FromStr for JwtAlgorithm {
    type Err = PluginError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_uppercase().as_str() {
            "HS256" => Ok(Self::HS256),
            "HS384" => Ok(Self::HS384),
            "HS512" => Ok(Self::HS512),
            "RS256" => Ok(Self::RS256),
            "RS384" => Ok(Self::RS384),
            "RS512" => Ok(Self::RS512),
            "ES256" => Ok(Self::ES256),
            "ES384" => Ok(Self::ES384),
            "EDDSA" => Ok(Self::EdDSA),
            other => Err(PluginError::Config(format!(
                "Unsupported JWT algorithm '{other}'. Supported: HS256, HS384, HS512, RS256, RS384, RS512, ES256, ES384, EdDSA"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JwtVerifyError {
    MalformedToken,
    AlgorithmMismatch,
    NoActiveKeys,
    UnknownKid,
    SignatureLengthMismatch,
    InvalidSignature,
    MissingExp,
    TokenExpired,
    InvalidNumericDate,
    TokenNotBefore,
    IssuerMismatch,
    AudienceMismatch,
    ClaimAssertionFailed,
}

fn parse_pem_to_der(pem_str: &str) -> Result<Vec<u8>, PluginError> {
    let mut in_key = false;
    let mut b64_lines = String::new();
    for line in pem_str.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("-----BEGIN") {
            in_key = true;
            continue;
        }
        if trimmed.starts_with("-----END") {
            break;
        }
        if in_key {
            b64_lines.push_str(trimmed);
        }
    }
    if b64_lines.is_empty() {
        if let Ok(der) = BASE64_STANDARD.decode(pem_str.trim()) {
            return Ok(der);
        }
        return Err(PluginError::Config(
            "Public key PEM must contain valid -----BEGIN/END----- banners or raw base64 DER"
                .into(),
        ));
    }
    BASE64_STANDARD
        .decode(&b64_lines)
        .map_err(|e| PluginError::Config(format!("Failed to base64-decode public key DER: {e}")))
}

#[inline]
fn read_asn1_tlv(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    if data.len() < 2 {
        return None;
    }
    let tag = data[0];
    let (len, offset) = if data[1] < 0x80 {
        (data[1] as usize, 2)
    } else {
        let len_bytes = (data[1] & 0x7f) as usize;
        if len_bytes == 0 || len_bytes > 4 || data.len() < 2 + len_bytes {
            return None;
        }
        let mut l = 0usize;
        for i in 0..len_bytes {
            l = (l << 8) | (data[2 + i] as usize);
        }
        (l, 2 + len_bytes)
    };
    if data.len() < offset + len {
        return None;
    }
    Some((tag, &data[offset..offset + len], &data[offset + len..]))
}

fn extract_raw_public_key(der: &[u8], is_rsa: bool) -> Result<Vec<u8>, PluginError> {
    if der.is_empty() {
        return Err(PluginError::Config("Public key DER is empty".into()));
    }
    if !is_rsa && (der.len() == 32 || der[0] == 0x04) {
        return Ok(der.to_vec());
    }
    if der[0] != 0x30 {
        return Err(PluginError::Config(format!(
            "Invalid public key DER header: expected SEQUENCE (0x30), found 0x{:02x}",
            der[0]
        )));
    }
    let (tag, value, _) = read_asn1_tlv(der)
        .ok_or_else(|| PluginError::Config("Malformed ASN.1 SEQUENCE in public key".into()))?;
    if tag != 0x30 {
        return Err(PluginError::Config(
            "Expected SEQUENCE tag in public key".into(),
        ));
    }
    let (first_tag, _, rest) = read_asn1_tlv(value)
        .ok_or_else(|| PluginError::Config("Empty ASN.1 SEQUENCE in public key".into()))?;

    if is_rsa && first_tag == 0x02 {
        return Ok(der.to_vec());
    }
    if first_tag == 0x30 {
        let (second_tag, bitstring_val, _) = read_asn1_tlv(rest).ok_or_else(|| {
            PluginError::Config("Missing SubjectPublicKey BIT STRING in SPKI".into())
        })?;
        if second_tag != 0x03 || bitstring_val.is_empty() || bitstring_val[0] != 0 {
            return Err(PluginError::Config(
                "Invalid SubjectPublicKey BIT STRING in SPKI".into(),
            ));
        }
        return Ok(bitstring_val[1..].to_vec());
    }
    Ok(der.to_vec())
}

fn extract_rsa_modulus_len(pkcs1_der: &[u8]) -> Option<usize> {
    let (tag, value, _) = read_asn1_tlv(pkcs1_der)?;
    if tag != 0x30 {
        return None;
    }
    let (tag_n, mut val_n, _) = read_asn1_tlv(value)?;
    if tag_n != 0x02 || val_n.is_empty() {
        return None;
    }
    while val_n.len() > 1 && val_n[0] == 0x00 {
        val_n = &val_n[1..];
    }
    Some(val_n.len())
}

#[inline]
fn decode_base64url_to_slice<'a>(s: &str, buf: &'a mut [u8]) -> Result<&'a [u8], JwtVerifyError> {
    let s_clean = s.trim();
    if s_clean.is_empty() {
        return Err(JwtVerifyError::MalformedToken);
    }
    let len = if s_clean.ends_with('=') {
        BASE64_URL_SAFE
            .decode_slice(s_clean.as_bytes(), buf)
            .map_err(|_| JwtVerifyError::MalformedToken)?
    } else {
        BASE64_URL_SAFE_NO_PAD
            .decode_slice(s_clean.as_bytes(), buf)
            .map_err(|_| JwtVerifyError::MalformedToken)?
    };
    Ok(&buf[..len])
}

fn decode_base64url(s: &str) -> Result<Vec<u8>, JwtVerifyError> {
    let s_clean = s.trim();
    if s_clean.is_empty() {
        return Err(JwtVerifyError::MalformedToken);
    }
    if s_clean.ends_with('=') {
        BASE64_URL_SAFE
            .decode(s_clean)
            .map_err(|_| JwtVerifyError::MalformedToken)
    } else {
        BASE64_URL_SAFE_NO_PAD
            .decode(s_clean)
            .map_err(|_| JwtVerifyError::MalformedToken)
    }
}

#[derive(Clone)]
pub enum VerifierKey {
    Hmac {
        key: hmac::Key,
        raw_secret: Vec<u8>,
        expected_sig_len: usize,
    },
    Rsa {
        public_key_der: Vec<u8>,
        expected_sig_len: usize,
    },
    Ecdsa {
        public_key_raw: Vec<u8>,
        expected_sig_len: usize,
    },
    Ed25519 {
        public_key_raw: [u8; 32],
    },
}

impl VerifierKey {
    pub fn from_hmac_bytes(alg: JwtAlgorithm, secret: &[u8]) -> Result<Self, PluginError> {
        let (hmac_alg, expected_sig_len) = match alg {
            JwtAlgorithm::HS256 => (hmac::HMAC_SHA256, 32),
            JwtAlgorithm::HS384 => (hmac::HMAC_SHA384, 48),
            JwtAlgorithm::HS512 => (hmac::HMAC_SHA512, 64),
            other => {
                return Err(PluginError::Config(format!(
                    "Algorithm '{}' is not a symmetric HMAC algorithm",
                    other.as_str()
                )));
            }
        };
        if secret.is_empty() {
            return Err(PluginError::Config(
                "HMAC secret bytes cannot be empty".into(),
            ));
        }
        Ok(Self::Hmac {
            key: hmac::Key::new(hmac_alg, secret),
            raw_secret: secret.to_vec(),
            expected_sig_len,
        })
    }

    pub fn new(
        alg: JwtAlgorithm,
        secret_key: Option<&str>,
        public_key_pem: Option<&str>,
    ) -> Result<Self, PluginError> {
        if alg.is_symmetric() {
            let secret = secret_key.filter(|s| !s.trim().is_empty()).ok_or_else(|| {
                PluginError::Config(format!(
                    "HMAC algorithm '{}' requires 'secret_key' to be configured",
                    alg.as_str()
                ))
            })?;
            return Self::from_hmac_bytes(alg, secret.as_bytes());
        }

        let pem = public_key_pem
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                PluginError::Config(format!(
                    "Algorithm '{}' requires 'public_key_pem' to be configured",
                    alg.as_str()
                ))
            })?;
        let der = parse_pem_to_der(pem)?;

        if alg.is_rsa() {
            let pkcs1_der = extract_raw_public_key(&der, true)?;
            let modulus_len = extract_rsa_modulus_len(&pkcs1_der).ok_or_else(|| {
                PluginError::Config("Failed to parse RSA modulus from public key".into())
            })?;
            if modulus_len < 256 {
                return Err(PluginError::Config(format!(
                    "RSA key modulus length must be at least 2048 bits (got {} bits)",
                    modulus_len * 8
                )));
            }
            return Ok(Self::Rsa {
                public_key_der: pkcs1_der,
                expected_sig_len: modulus_len,
            });
        }

        let raw = extract_raw_public_key(&der, false)?;
        if alg == JwtAlgorithm::EdDSA {
            let public_key_raw: [u8; 32] = raw.try_into().map_err(|v: Vec<u8>| {
                PluginError::Config(format!(
                    "EdDSA requires a 32-byte Ed25519 public key (got {} bytes)",
                    v.len()
                ))
            })?;
            return Ok(Self::Ed25519 { public_key_raw });
        }

        let expected_sig_len = match alg {
            JwtAlgorithm::ES256 => {
                if raw.len() != 65 || raw[0] != 0x04 {
                    return Err(PluginError::Config(
                        "ES256 requires P-256 public key (65 bytes uncompressed 0x04||X||Y)".into(),
                    ));
                }
                64
            }
            JwtAlgorithm::ES384 => {
                if raw.len() != 97 || raw[0] != 0x04 {
                    return Err(PluginError::Config(
                        "ES384 requires P-384 public key (97 bytes uncompressed 0x04||X||Y)".into(),
                    ));
                }
                96
            }
            _ => unreachable!(),
        };
        Ok(Self::Ecdsa {
            public_key_raw: raw,
            expected_sig_len,
        })
    }

    #[inline(always)]
    pub fn raw_bytes(&self) -> &[u8] {
        match self {
            Self::Hmac { raw_secret, .. } => raw_secret,
            Self::Rsa { public_key_der, .. } => public_key_der,
            Self::Ecdsa { public_key_raw, .. } => public_key_raw,
            Self::Ed25519 { public_key_raw } => public_key_raw,
        }
    }

    #[inline(always)]
    pub fn is_compatible_with(&self, alg: JwtAlgorithm) -> bool {
        match (self, alg) {
            (Self::Hmac { .. }, _) => alg.is_symmetric(),
            (Self::Rsa { .. }, _) => alg.is_rsa(),
            (
                Self::Ecdsa {
                    expected_sig_len, ..
                },
                JwtAlgorithm::ES256,
            ) => *expected_sig_len == 64,
            (
                Self::Ecdsa {
                    expected_sig_len, ..
                },
                JwtAlgorithm::ES384,
            ) => *expected_sig_len == 96,
            (Self::Ed25519 { .. }, JwtAlgorithm::EdDSA) => true,
            _ => false,
        }
    }

    #[inline(always)]
    pub const fn expected_sig_len(&self) -> usize {
        match self {
            Self::Hmac {
                expected_sig_len, ..
            }
            | Self::Rsa {
                expected_sig_len, ..
            }
            | Self::Ecdsa {
                expected_sig_len, ..
            } => *expected_sig_len,
            Self::Ed25519 { .. } => 64,
        }
    }
}

#[inline]
fn verify_slot_signature(
    alg: JwtAlgorithm,
    key_bytes: &[u8],
    hmac_key: Option<&hmac::Key>,
    expected_sig_len: usize,
    signing_input: &[u8],
    signature_bytes: &[u8],
) -> Result<(), JwtVerifyError> {
    if signature_bytes.len() != expected_sig_len {
        return Err(JwtVerifyError::SignatureLengthMismatch);
    }

    match alg {
        JwtAlgorithm::HS256 | JwtAlgorithm::HS384 | JwtAlgorithm::HS512 => {
            if let Some(key) = hmac_key {
                hmac::verify(key, signing_input, signature_bytes)
                    .map_err(|_| JwtVerifyError::InvalidSignature)
            } else {
                let ring_alg = match alg {
                    JwtAlgorithm::HS256 => hmac::HMAC_SHA256,
                    JwtAlgorithm::HS384 => hmac::HMAC_SHA384,
                    JwtAlgorithm::HS512 => hmac::HMAC_SHA512,
                    _ => unreachable!(),
                };
                hmac::verify(
                    &hmac::Key::new(ring_alg, key_bytes),
                    signing_input,
                    signature_bytes,
                )
                .map_err(|_| JwtVerifyError::InvalidSignature)
            }
        }
        JwtAlgorithm::RS256 => {
            UnparsedPublicKey::new(&signature::RSA_PKCS1_2048_8192_SHA256, key_bytes)
                .verify(signing_input, signature_bytes)
                .map_err(|_| JwtVerifyError::InvalidSignature)
        }
        JwtAlgorithm::RS384 => {
            UnparsedPublicKey::new(&signature::RSA_PKCS1_2048_8192_SHA384, key_bytes)
                .verify(signing_input, signature_bytes)
                .map_err(|_| JwtVerifyError::InvalidSignature)
        }
        JwtAlgorithm::RS512 => {
            UnparsedPublicKey::new(&signature::RSA_PKCS1_2048_8192_SHA512, key_bytes)
                .verify(signing_input, signature_bytes)
                .map_err(|_| JwtVerifyError::InvalidSignature)
        }
        JwtAlgorithm::ES256 => {
            UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, key_bytes)
                .verify(signing_input, signature_bytes)
                .map_err(|_| JwtVerifyError::InvalidSignature)
        }
        JwtAlgorithm::ES384 => {
            UnparsedPublicKey::new(&signature::ECDSA_P384_SHA384_FIXED, key_bytes)
                .verify(signing_input, signature_bytes)
                .map_err(|_| JwtVerifyError::InvalidSignature)
        }
        JwtAlgorithm::EdDSA => UnparsedPublicKey::new(&signature::ED25519, key_bytes)
            .verify(signing_input, signature_bytes)
            .map_err(|_| JwtVerifyError::InvalidSignature),
    }
}

pub struct VerifiedToken {
    pub exp_epoch_secs: u64,
    pub key_tag: u64,
    pub projected_claims: Option<ProjectedClaims>,
}

pub struct JwtValidationPolicy<'a> {
    pub boot_salt: &'a [u8; 32],
    pub key_table: &'a JwksKeyTable,
    pub validate_exp: bool,
    pub clock_skew_secs: u64,
    pub expected_issuer: Option<&'a str>,
    pub expected_audience: Option<&'a str>,
    pub claims_to_headers: &'a [(ClaimPath, HeaderKey)],
    pub assert_claims: &'a [(ClaimPath, Box<str>)],
}

#[derive(Deserialize)]
struct JoseHeader<'a> {
    alg: &'a str,
    #[serde(default, borrow)]
    kid: Option<Cow<'a, str>>,
    #[serde(default)]
    crit: Option<Vec<String>>,
}

#[inline]
fn skip_json_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

#[inline]
fn scan_plain_json_str(b: &[u8], i: usize) -> Option<(&[u8], usize)> {
    if i >= b.len() || b[i] != b'"' {
        return None;
    }
    let start = i + 1;
    let rel = memchr::memchr2(b'"', b'\\', &b[start..])?;
    let pos = start + rel;
    if b[pos] == b'\\' {
        return None;
    }
    Some((&b[start..pos], pos + 1))
}

#[inline]
fn parse_jose_header_fast(bytes: &[u8]) -> Option<(u8, Option<&[u8]>)> {
    let mut i = skip_json_ws(bytes, 0);
    if bytes.get(i).copied() != Some(b'{') {
        return None;
    }
    i = skip_json_ws(bytes, i + 1);
    let mut alg_u4: Option<u8> = None;
    let mut kid: Option<&[u8]> = None;

    if bytes.get(i).copied() == Some(b'}') {
        return None;
    }

    loop {
        let (key, next_i) = scan_plain_json_str(bytes, i)?;
        i = skip_json_ws(bytes, next_i);
        if bytes.get(i).copied() != Some(b':') {
            return None;
        }
        i = skip_json_ws(bytes, i + 1);
        if key == b"crit" {
            return None;
        }
        let (val, val_end) = scan_plain_json_str(bytes, i)?;
        if key == b"alg" {
            let s = std::str::from_utf8(val).ok()?;
            alg_u4 = Some(JwtAlgorithm::parse_alg_u4(s)?);
        } else if key == b"kid" {
            kid = Some(val);
        }
        i = skip_json_ws(bytes, val_end);
        match bytes.get(i).copied() {
            Some(b',') => i = skip_json_ws(bytes, i + 1),
            Some(b'}') => {
                i = skip_json_ws(bytes, i + 1);
                if i == bytes.len() {
                    return alg_u4.map(|a| (a, kid));
                }
                return None;
            }
            _ => return None,
        }
    }
}

#[inline(never)]
pub fn verify_jwt(
    token: &str,
    policy: &JwtValidationPolicy<'_>,
    now_epoch: u64,
) -> Result<VerifiedToken, JwtVerifyError> {
    let token_bytes = token.as_bytes();
    let first_dot = memchr::memchr(b'.', token_bytes).ok_or(JwtVerifyError::MalformedToken)?;
    let rest_bytes = &token_bytes[first_dot + 1..];
    let second_dot_offset =
        memchr::memchr(b'.', rest_bytes).ok_or(JwtVerifyError::MalformedToken)?;
    let second_dot = first_dot + 1 + second_dot_offset;

    if first_dot == 0
        || second_dot_offset == 0
        || second_dot + 1 >= token_bytes.len()
        || memchr::memchr(b'.', &rest_bytes[second_dot_offset + 1..]).is_some()
    {
        return Err(JwtVerifyError::MalformedToken);
    }

    let header_b64 = &token[..first_dot];
    let payload_b64 = &token[first_dot + 1..second_dot];
    let signature_b64 = &token[second_dot + 1..];
    let signing_input = &token_bytes[..second_dot];

    let mut header_stack_buf = [0u8; 512];
    let header_bytes = decode_base64url_to_slice(header_b64, &mut header_stack_buf)?;

    let (header_alg_u4, slot_idx) = if let Some((alg_u4, kid_opt)) =
        parse_jose_header_fast(header_bytes)
    {
        let idx = match kid_opt {
            Some(kid_bytes) => {
                let kid_u64 = hash_kid_salted(kid_bytes, policy.boot_salt);
                policy.key_table.resolve_slot_by_kid_u64(kid_u64)?
            }
            None => policy.key_table.resolve_slot_without_kid()?,
        };
        (alg_u4, idx)
    } else {
        let header_json: JoseHeader<'_> =
            serde_json::from_slice(header_bytes).map_err(|_| JwtVerifyError::MalformedToken)?;
        if header_json.crit.as_ref().is_some_and(|c| !c.is_empty()) {
            return Err(JwtVerifyError::MalformedToken);
        }
        let alg_u4 =
            JwtAlgorithm::parse_alg_u4(header_json.alg).ok_or(JwtVerifyError::AlgorithmMismatch)?;
        let idx = match header_json.kid.as_deref() {
            Some(kid_str) => {
                let kid_u64 = hash_kid_salted(kid_str.as_bytes(), policy.boot_salt);
                policy.key_table.resolve_slot_by_kid_u64(kid_u64)?
            }
            None => policy.key_table.resolve_slot_without_kid()?,
        };
        (alg_u4, idx)
    };

    let slot_alg_u4 = policy.key_table.alg_u4(slot_idx);
    if header_alg_u4 != slot_alg_u4 {
        return Err(JwtVerifyError::AlgorithmMismatch);
    }
    let slot_alg = JwtAlgorithm::from_u4(slot_alg_u4).ok_or(JwtVerifyError::AlgorithmMismatch)?;
    let (key_bytes, expected_sig_len) = policy.key_table.key_bytes_for(slot_idx);
    let hmac_opt = policy.key_table.hmac_key_for(slot_idx);
    let key_tag = policy.key_table.key_tags.0[slot_idx];

    let mut sig_stack_buf = [0u8; 1024];
    let signature_bytes = decode_base64url_to_slice(signature_b64, &mut sig_stack_buf)?;
    verify_slot_signature(
        slot_alg,
        key_bytes,
        hmac_opt,
        expected_sig_len,
        signing_input,
        signature_bytes,
    )?;

    let mut payload_stack_buf = [0u8; 2048];
    let payload_bytes = if payload_b64.len() <= 2048 * 4 / 3 {
        let slice = decode_base64url_to_slice(payload_b64, &mut payload_stack_buf)?;
        Cow::Borrowed(slice)
    } else {
        Cow::Owned(decode_base64url(payload_b64)?)
    };

    let claim_policy = ClaimEvalPolicy {
        validate_exp: policy.validate_exp,
        clock_skew_secs: policy.clock_skew_secs,
        expected_issuer: policy.expected_issuer,
        expected_audience: policy.expected_audience,
        claims_to_headers: policy.claims_to_headers,
        assert_claims: policy.assert_claims,
    };
    let evaluated = eval_jwt_payload_streaming(&payload_bytes, &claim_policy, now_epoch)?;

    Ok(VerifiedToken {
        exp_epoch_secs: evaluated.exp_epoch_secs,
        key_tag,
        projected_claims: evaluated.projected_claims,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn sign_hs256(secret: &str, header: &str, payload: &str) -> String {
        let h = BASE64_URL_SAFE_NO_PAD.encode(header.as_bytes());
        let p = BASE64_URL_SAFE_NO_PAD.encode(payload.as_bytes());
        let input = format!("{h}.{p}");
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
        let sig = hmac::sign(&key, input.as_bytes());
        format!("{input}.{}", BASE64_URL_SAFE_NO_PAD.encode(sig.as_ref()))
    }

    #[test]
    fn verify_hs256_and_crit_rejection() {
        let secret = "aurora-test-secret-1234567890";
        let salt = [0x22u8; 32];
        let key = VerifierKey::new(JwtAlgorithm::HS256, Some(secret), None).unwrap();
        let table = JwksKeyTable::with_static_key(key, JwtAlgorithm::HS256, &salt);
        let claims = vec![(
            ClaimPath::compile("sub"),
            HeaderKey::from_static("x-user-id"),
        )];
        let asserts = vec![(ClaimPath::compile("role"), "admin".into())];
        let policy = JwtValidationPolicy {
            boot_salt: &salt,
            key_table: &table,
            validate_exp: true,
            clock_skew_secs: 60,
            expected_issuer: Some("https://auth.aurora.local"),
            expected_audience: Some("aurora-api"),
            claims_to_headers: &claims,
            assert_claims: &asserts,
        };

        let tok = sign_hs256(
            secret,
            r#"{"alg":"HS256","typ":"JWT"}"#,
            r#"{"sub":"u42","iss":"https://auth.aurora.local","aud":"aurora-api","role":"admin","exp":2000000000}"#,
        );
        let ok = verify_jwt(&tok, &policy, 1_700_000_000).unwrap();
        assert_eq!(ok.exp_epoch_secs, 2_000_000_060);
        let proj = ok.projected_claims.unwrap();
        assert_eq!(proj.len(), 1);
        assert_eq!(proj[0].0, 0);
        assert_eq!(proj[0].1.as_ref(), b"u42");

        let crit_tok = sign_hs256(
            secret,
            r#"{"alg":"HS256","crit":["b64"]}"#,
            r#"{"sub":"u42","iss":"https://auth.aurora.local","aud":"aurora-api","role":"admin","exp":2000000000}"#,
        );
        assert_eq!(
            verify_jwt(&crit_tok, &policy, 1_700_000_000).err(),
            Some(JwtVerifyError::MalformedToken)
        );
    }

    #[test]
    fn verify_eddsa() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let mut spki = vec![
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        spki.extend_from_slice(kp.public_key().as_ref());
        let pem = format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----",
            BASE64_STANDARD.encode(&spki)
        );

        let salt = [0x33u8; 32];
        let key = VerifierKey::new(JwtAlgorithm::EdDSA, None, Some(&pem)).unwrap();
        let table = JwksKeyTable::with_static_key(key, JwtAlgorithm::EdDSA, &salt);
        let h = BASE64_URL_SAFE_NO_PAD.encode(br#"{"alg":"EdDSA","kid":"ed-1"}"#);
        let p = BASE64_URL_SAFE_NO_PAD.encode(br#"{"sub":"ed","exp":2000000000}"#);
        let input = format!("{h}.{p}");
        let sig = kp.sign(input.as_bytes());
        let tok = format!("{input}.{}", BASE64_URL_SAFE_NO_PAD.encode(sig.as_ref()));

        let policy = JwtValidationPolicy {
            boot_salt: &salt,
            key_table: &table,
            validate_exp: true,
            clock_skew_secs: 0,
            expected_issuer: None,
            expected_audience: None,
            claims_to_headers: &[],
            assert_claims: &[],
        };
        assert!(verify_jwt(&tok, &policy, 1_700_000_000).is_ok());
    }
}
