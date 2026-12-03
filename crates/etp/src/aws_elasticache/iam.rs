use std::fmt::Write as _;

use ring::{digest, hmac};

#[derive(Clone)]
pub struct AwsIamSigner {
    pub region: String,
    pub replication_group_id: String,
    pub username: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

impl AwsIamSigner {
    pub fn sign_auth_token(&self, unix_secs: u64) -> String {
        let (date_stamp, amz_date) = format_amz_timestamps(unix_secs);
        let scope = format!("{date_stamp}/{}/elasticache/aws4_request", self.region);
        let host = format!("{}/", self.replication_group_id);

        let mut query = format!(
            "Action=connect&User={}&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={}%2F{}%2F{}%2Felasticache%2Faws4_request&X-Amz-Date={amz_date}&X-Amz-Expires=900",
            pct_encode(&self.username),
            pct_encode(&self.access_key_id),
            date_stamp,
            pct_encode(&self.region),
        );
        if let Some(ref sts) = self.session_token {
            query.push_str("&X-Amz-Security-Token=");
            query.push_str(&pct_encode(sts));
        }
        query.push_str("&X-Amz-SignedHeaders=host");

        let canonical = format!(
            "GET\n/\n{query}\nhost:{}\n\nhost\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            self.replication_group_id
        );
        let hash = hex_lower(digest::digest(&digest::SHA256, canonical.as_bytes()).as_ref());
        let string_to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{hash}");

        let k_secret = format!("AWS4{}", self.secret_access_key);
        let k_date = hmac_sha256(k_secret.as_bytes(), date_stamp.as_bytes());
        let k_region = hmac_sha256(&k_date, self.region.as_bytes());
        let k_service = hmac_sha256(&k_region, b"elasticache");
        let k_signing = hmac_sha256(&k_service, b"aws4_request");
        let sig = hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

        format!("{host}?{query}&X-Amz-Signature={sig}")
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&k, data).as_ref().to_vec()
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn pct_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn format_amz_timestamps(unix_secs: u64) -> (String, String) {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    let date = format!("{year:04}{m:02}{d:02}");
    let full = format!("{date}T{hh:02}{mm:02}{ss:02}Z");
    (date, full)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_elasticache_iam_presigned_token_format() {
        let signer = AwsIamSigner {
            region: "us-east-1".into(),
            replication_group_id: "velda-rl-rg".into(),
            username: "velda_edge".into(),
            access_key_id: "AKIAEXAMPLE".into(),
            secret_access_key: "SECRETEXAMPLE".into(),
            session_token: None,
        };
        let tok = signer.sign_auth_token(1_700_000_000);
        assert!(tok.starts_with(
            "velda-rl-rg/?Action=connect&User=velda_edge&X-Amz-Algorithm=AWS4-HMAC-SHA256"
        ));
        assert!(tok.contains("X-Amz-Expires=900"));
        assert!(tok.contains("X-Amz-Signature="));
    }
}
