use aurora_engine::lut::decimal::fast_write_u64;
use ring::{digest, hmac};

use crate::wire_baked::format_hex64;

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

fn encode_s3_canonical_uri_into(path: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(path.len());
    for &b in path {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b);
        } else {
            out.push(b'%');
            out.push(HEX_UPPER[(b >> 4) as usize]);
            out.push(HEX_UPPER[(b & 0x0f) as usize]);
        }
    }
}

pub(super) struct SigV4Signer {
    access_key_id: String,
    aws4_secret: Vec<u8>,
    region: String,
    host_header: String,
    cached_date: [u8; 8],
    cached_signing_key: Option<hmac::Key>,
    encoded_uri_buf: Vec<u8>,
    canon_req_buf: Vec<u8>,
    sts_buf: Vec<u8>,
}

impl SigV4Signer {
    pub(super) fn new(
        access_key_id: impl Into<String>,
        secret_access_key: &str,
        region: impl Into<String>,
        host_header: impl Into<String>,
    ) -> Self {
        let mut aws4_secret = Vec::with_capacity(4 + secret_access_key.len());
        aws4_secret.extend_from_slice(b"AWS4");
        aws4_secret.extend_from_slice(secret_access_key.as_bytes());
        Self {
            access_key_id: access_key_id.into(),
            aws4_secret,
            region: region.into(),
            host_header: host_header.into(),
            cached_date: [0u8; 8],
            cached_signing_key: None,
            encoded_uri_buf: Vec::with_capacity(128),
            canon_req_buf: Vec::with_capacity(512),
            sts_buf: Vec::with_capacity(192),
        }
    }

    fn sign_sts_for_date(&mut self, date_yyyymmdd: &[u8; 8]) -> hmac::Tag {
        let key = if &self.cached_date == date_yyyymmdd
            && let Some(ref cached) = self.cached_signing_key
        {
            cached
        } else {
            let k_secret = hmac::Key::new(hmac::HMAC_SHA256, &self.aws4_secret);
            let k_date = hmac::sign(&k_secret, date_yyyymmdd);
            let k_date_key = hmac::Key::new(hmac::HMAC_SHA256, k_date.as_ref());
            let k_region = hmac::sign(&k_date_key, self.region.as_bytes());
            let k_region_key = hmac::Key::new(hmac::HMAC_SHA256, k_region.as_ref());
            let k_service = hmac::sign(&k_region_key, b"s3");
            let k_service_key = hmac::Key::new(hmac::HMAC_SHA256, k_service.as_ref());
            let k_signing = hmac::sign(&k_service_key, b"aws4_request");

            self.cached_date = *date_yyyymmdd;
            self.cached_signing_key
                .insert(hmac::Key::new(hmac::HMAC_SHA256, k_signing.as_ref()))
        };
        hmac::sign(key, &self.sts_buf)
    }

    pub(super) fn write_signed_put_headers(
        &mut self,
        raw_uri: &[u8],
        payload_len: usize,
        payload_sha256_hex: &[u8; 64],
        timestamps: &([u8; 8], [u8; 16]),
        session_token: Option<&str>,
        out_head: &mut Vec<u8>,
    ) {
        let (date_short, amz_date) = timestamps;
        let signed_headers: &[u8] = if session_token.is_some() {
            b"host;x-amz-content-sha256;x-amz-date;x-amz-security-token"
        } else {
            b"host;x-amz-content-sha256;x-amz-date"
        };

        encode_s3_canonical_uri_into(raw_uri, &mut self.encoded_uri_buf);

        self.canon_req_buf.clear();
        self.canon_req_buf.extend_from_slice(b"PUT\n");
        self.canon_req_buf.extend_from_slice(&self.encoded_uri_buf);
        self.canon_req_buf.extend_from_slice(b"\n\nhost:");
        self.canon_req_buf
            .extend_from_slice(self.host_header.as_bytes());
        self.canon_req_buf
            .extend_from_slice(b"\nx-amz-content-sha256:");
        self.canon_req_buf.extend_from_slice(payload_sha256_hex);
        self.canon_req_buf.extend_from_slice(b"\nx-amz-date:");
        self.canon_req_buf.extend_from_slice(amz_date);
        self.canon_req_buf.push(b'\n');
        if let Some(tok) = session_token {
            self.canon_req_buf
                .extend_from_slice(b"x-amz-security-token:");
            self.canon_req_buf.extend_from_slice(tok.as_bytes());
            self.canon_req_buf.push(b'\n');
        }
        self.canon_req_buf.push(b'\n');
        self.canon_req_buf.extend_from_slice(signed_headers);
        self.canon_req_buf.push(b'\n');
        self.canon_req_buf.extend_from_slice(payload_sha256_hex);

        let canon_digest = digest::digest(&digest::SHA256, &self.canon_req_buf);
        let mut canon_hex = [0u8; 64];
        if let Ok(arr) = <&[u8; 32]>::try_from(canon_digest.as_ref()) {
            format_hex64(arr, &mut canon_hex);
        }

        self.sts_buf.clear();
        self.sts_buf.extend_from_slice(b"AWS4-HMAC-SHA256\n");
        self.sts_buf.extend_from_slice(amz_date);
        self.sts_buf.push(b'\n');
        self.sts_buf.extend_from_slice(date_short);
        self.sts_buf.push(b'/');
        self.sts_buf.extend_from_slice(self.region.as_bytes());
        self.sts_buf.extend_from_slice(b"/s3/aws4_request\n");
        self.sts_buf.extend_from_slice(&canon_hex);

        let sig = self.sign_sts_for_date(date_short);
        let mut sig_hex = [0u8; 64];
        if let Ok(arr) = <&[u8; 32]>::try_from(sig.as_ref()) {
            format_hex64(arr, &mut sig_hex);
        }

        out_head.clear();
        out_head.extend_from_slice(b"PUT ");
        out_head.extend_from_slice(&self.encoded_uri_buf);
        out_head.extend_from_slice(b" HTTP/1.1\r\nHost: ");
        out_head.extend_from_slice(self.host_header.as_bytes());
        out_head.extend_from_slice(b"\r\nx-amz-date: ");
        out_head.extend_from_slice(amz_date);
        out_head.extend_from_slice(b"\r\nx-amz-content-sha256: ");
        out_head.extend_from_slice(payload_sha256_hex);
        out_head.extend_from_slice(b"\r\n");
        if let Some(tok) = session_token {
            out_head.extend_from_slice(b"x-amz-security-token: ");
            out_head.extend_from_slice(tok.as_bytes());
            out_head.extend_from_slice(b"\r\n");
        }
        out_head.extend_from_slice(b"Authorization: AWS4-HMAC-SHA256 Credential=");
        out_head.extend_from_slice(self.access_key_id.as_bytes());
        out_head.push(b'/');
        out_head.extend_from_slice(date_short);
        out_head.push(b'/');
        out_head.extend_from_slice(self.region.as_bytes());
        out_head.extend_from_slice(b"/s3/aws4_request, SignedHeaders=");
        out_head.extend_from_slice(signed_headers);
        out_head.extend_from_slice(b", Signature=");
        out_head.extend_from_slice(&sig_hex);
        out_head.extend_from_slice(b"\r\nContent-Length: ");
        fast_write_u64(out_head, payload_len as u64);
        out_head.extend_from_slice(b"\r\nConnection: keep-alive\r\n\r\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire_baked::format_amz_timestamps_bytes;

    #[test]
    fn sign_put() {
        let mut signer = SigV4Signer::new(
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "us-east-1",
            "s3.amazonaws.com",
        );
        let payload_hash = digest::digest(&digest::SHA256, b"hello");
        let mut hash_hex = [0u8; 64];
        format_hex64(payload_hash.as_ref().try_into().unwrap(), &mut hash_hex);
        let timestamps = format_amz_timestamps_bytes(1_732_015_800);

        let mut h1 = Vec::new();
        let mut h2 = Vec::new();
        signer.write_signed_put_headers(
            b"/bucket/obj.jsonl",
            5,
            &hash_hex,
            &timestamps,
            None,
            &mut h1,
        );
        signer.write_signed_put_headers(
            b"/bucket/obj.jsonl",
            5,
            &hash_hex,
            &timestamps,
            None,
            &mut h2,
        );
        assert_eq!(h1, h2);
        let text = std::str::from_utf8(&h1).unwrap();
        assert!(text.contains(
            "Authorization: AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20241119/us-east-1/s3/aws4_request"
        ));
        assert!(text.contains("Content-Length: 5\r\n"));
    }
}
