use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

use aurora_engine::HeaderKey;
use http::header::HeaderValue;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};

use super::cache::ProjectedClaims;
use super::crypto::JwtVerifyError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimPath {
    segments: Box<[Box<str>]>,
}

impl ClaimPath {
    pub fn compile(path: &str) -> Self {
        let segments = path
            .split('.')
            .map(|s| s.to_string().into_boxed_str())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self { segments }
    }

    #[inline(always)]
    pub(crate) fn segments(&self) -> &[Box<str>] {
        &self.segments
    }
}

pub fn value_to_header_string(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(if *b { "true".into() } else { "false".into() }),
        serde_json::Value::Array(arr) => {
            let mut out = String::new();
            for item in arr {
                let piece: Cow<'_, str> = match item {
                    serde_json::Value::String(s) => Cow::Borrowed(s.as_str()),
                    serde_json::Value::Number(n) => Cow::Owned(n.to_string()),
                    _ => continue,
                };
                if !out.is_empty() {
                    out.push_str(", ");
                }
                out.push_str(&piece);
            }
            (!out.is_empty()).then_some(out)
        }
        _ => None,
    }
}

pub fn resolve_claim_path(value: &serde_json::Value, path: &str) -> Option<String> {
    let mut current = value;
    for segment in path.split('.') {
        match current {
            serde_json::Value::Object(map) => current = map.get(segment)?,
            _ => return None,
        }
    }
    value_to_header_string(current)
}

#[inline]
fn format_u64_ascii(mut n: u64, buf: &mut [u8; 20]) -> &[u8] {
    if n == 0 {
        buf[19] = b'0';
        return &buf[19..20];
    }
    let mut pos = 20usize;
    while n > 0 {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    &buf[pos..20]
}

#[inline]
fn format_i64_ascii(n: i64, buf: &mut [u8; 21]) -> &[u8] {
    if n >= 0 {
        let mut sub = [0u8; 20];
        let s = format_u64_ascii(n as u64, &mut sub);
        let start = 21 - s.len();
        buf[start..21].copy_from_slice(s);
        return &buf[start..21];
    }
    let mut sub = [0u8; 20];
    let s = format_u64_ascii(n.unsigned_abs(), &mut sub);
    let start = 20 - s.len();
    buf[start] = b'-';
    buf[start + 1..21].copy_from_slice(s);
    &buf[start..21]
}

pub(crate) struct ClaimEvalPolicy<'a> {
    pub validate_exp: bool,
    pub clock_skew_secs: u64,
    pub expected_issuer: Option<&'a str>,
    pub expected_audience: Option<&'a str>,
    pub claims_to_headers: &'a [(ClaimPath, HeaderKey)],
    pub assert_claims: &'a [(ClaimPath, Box<str>)],
}

pub(crate) struct EvaluatedJwtPayload {
    pub exp_epoch_secs: u64,
    pub projected_claims: Option<ProjectedClaims>,
}

struct EvalState<'a> {
    policy: &'a ClaimEvalPolicy<'a>,
    exp: Option<Result<u64, JwtVerifyError>>,
    nbf: Option<Result<u64, JwtVerifyError>>,
    iss_matched: Option<bool>,
    aud_matched: Option<bool>,
    header_slots: Vec<Option<Box<[u8]>>>,
    assert_mask: u64,
    assert_slots: Vec<bool>,
}

impl EvalState<'_> {
    #[inline(always)]
    fn set_assert(&mut self, idx: usize, ok: bool) {
        if self.policy.assert_claims.len() <= 64 {
            if ok {
                self.assert_mask |= 1u64 << idx;
            } else {
                self.assert_mask &= !(1u64 << idx);
            }
        } else {
            self.assert_slots[idx] = ok;
        }
    }
}

pub(crate) fn eval_jwt_payload_streaming(
    payload_bytes: &[u8],
    policy: &ClaimEvalPolicy<'_>,
    now_epoch: u64,
) -> Result<EvaluatedJwtPayload, JwtVerifyError> {
    let mut state = EvalState {
        policy,
        exp: None,
        nbf: None,
        iss_matched: None,
        aud_matched: None,
        header_slots: if policy.claims_to_headers.is_empty() {
            Vec::new()
        } else {
            vec![None; policy.claims_to_headers.len()]
        },
        assert_mask: 0,
        assert_slots: if policy.assert_claims.len() <= 64 {
            Vec::new()
        } else {
            vec![false; policy.assert_claims.len()]
        },
    };

    let mut de = serde_json::Deserializer::from_slice(payload_bytes);
    PayloadRootSeed { state: &mut state }
        .deserialize(&mut de)
        .map_err(|_| JwtVerifyError::MalformedToken)?;
    de.end().map_err(|_| JwtVerifyError::MalformedToken)?;

    let exp_for_cache = if policy.validate_exp {
        let exp = state.exp.ok_or(JwtVerifyError::MissingExp)??;
        let skewed_exp = exp.saturating_add(policy.clock_skew_secs);
        if now_epoch >= skewed_exp {
            return Err(JwtVerifyError::TokenExpired);
        }
        skewed_exp
    } else {
        u64::MAX
    };

    if let Some(nbf_res) = state.nbf {
        let nbf = nbf_res?;
        if now_epoch.saturating_add(policy.clock_skew_secs) < nbf {
            return Err(JwtVerifyError::TokenNotBefore);
        }
    }

    if policy.expected_issuer.is_some() && state.iss_matched != Some(true) {
        return Err(JwtVerifyError::IssuerMismatch);
    }

    if policy.expected_audience.is_some() && state.aud_matched != Some(true) {
        return Err(JwtVerifyError::AudienceMismatch);
    }

    let assertions_ok = if policy.assert_claims.len() <= 64 {
        let required = if policy.assert_claims.len() == 64 {
            u64::MAX
        } else {
            (1u64 << policy.assert_claims.len()) - 1
        };
        (state.assert_mask & required) == required
    } else {
        state.assert_slots.iter().all(|&ok| ok)
    };
    if !assertions_ok {
        return Err(JwtVerifyError::ClaimAssertionFailed);
    }

    let projected_claims = if policy.claims_to_headers.is_empty() {
        None
    } else {
        let mut pairs = Vec::with_capacity(policy.claims_to_headers.len());
        for (idx, hdr_opt) in state.header_slots.into_iter().enumerate() {
            if let Some(val) = hdr_opt
                && let Ok(i) = u8::try_from(idx)
            {
                pairs.push((i, val));
            }
        }
        (!pairs.is_empty()).then(|| Arc::from(pairs))
    };

    Ok(EvaluatedJwtPayload {
        exp_epoch_secs: exp_for_cache,
        projected_claims,
    })
}

struct BorrowKeySeed;

impl<'de> DeserializeSeed<'de> for BorrowKeySeed {
    type Value = Cow<'de, str>;

    #[inline]
    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct KeyVisitor;
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = Cow<'de, str>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("JSON object key string")
            }

            #[inline]
            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(Cow::Borrowed(v))
            }

            #[inline]
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Cow::Owned(v.to_owned()))
            }

            #[inline]
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(Cow::Owned(v))
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

struct PayloadRootSeed<'a, 's> {
    state: &'a mut EvalState<'s>,
}

impl<'de, 'a, 's> DeserializeSeed<'de> for PayloadRootSeed<'a, 's> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<(), D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_map(self)
    }
}

impl<'de, 'a, 's> Visitor<'de> for PayloadRootSeed<'a, 's> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JWT JSON payload object")
    }

    fn visit_map<A>(self, mut map: A) -> Result<(), A::Error>
    where
        A: MapAccess<'de>,
    {
        while let Some(key) = map.next_key_seed(BorrowKeySeed)? {
            let k = key.as_ref();
            let p = self.state.policy;
            let is_builtin = (p.validate_exp && k == "exp")
                || k == "nbf"
                || (p.expected_issuer.is_some() && k == "iss")
                || (p.expected_audience.is_some() && k == "aud");

            let any_hdr = has_prefix_or_terminal(p.claims_to_headers, &[], k);
            let any_assert = has_prefix_or_terminal(p.assert_claims, &[], k);

            if !is_builtin && !any_hdr && !any_assert {
                map.next_value::<IgnoredAny>()?;
                continue;
            }
            if is_builtin && !any_hdr && !any_assert {
                eval_root_builtin(k, self.state, &mut map)?;
                continue;
            }

            let key_buf = [k];
            map.next_value_seed(ScopedClaimSeed {
                state: self.state,
                prefix: &key_buf,
                at_root_builtin: is_builtin,
            })?;
        }
        Ok(())
    }
}

#[inline]
fn eval_root_builtin<'de, A: MapAccess<'de>>(
    k: &str,
    state: &mut EvalState<'_>,
    map: &mut A,
) -> Result<(), A::Error> {
    match k {
        "exp" => {
            state.exp = Some(map.next_value_seed(NumericDateSeed { ceil: false })?);
        }
        "nbf" => {
            state.nbf = Some(map.next_value_seed(NumericDateSeed { ceil: true })?);
        }
        "iss" => {
            let expected = state.policy.expected_issuer.unwrap_or("");
            state.iss_matched = Some(map.next_value_seed(ExactStrMatchSeed { expected })?);
        }
        "aud" => {
            let expected = state.policy.expected_audience.unwrap_or("");
            state.aud_matched = Some(map.next_value_seed(AudMatchSeed { expected })?);
        }
        _ => {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(())
}

trait HasClaimPath {
    fn claim_path(&self) -> &ClaimPath;
}

impl<V> HasClaimPath for (ClaimPath, V) {
    #[inline(always)]
    fn claim_path(&self) -> &ClaimPath {
        &self.0
    }
}

#[inline]
fn matches_prefix(path: &ClaimPath, prefix: &[&str]) -> bool {
    let segs = path.segments();
    segs.len() >= prefix.len()
        && segs
            .iter()
            .zip(prefix.iter())
            .all(|(seg, p)| seg.as_ref() == *p)
}

#[inline]
fn has_prefix_or_terminal<T: HasClaimPath>(items: &[T], prefix: &[&str], next_seg: &str) -> bool {
    items.iter().any(|item| {
        let segs = item.claim_path().segments();
        segs.len() > prefix.len()
            && segs[prefix.len()].as_ref() == next_seg
            && segs[..prefix.len()]
                .iter()
                .zip(prefix.iter())
                .all(|(s, p)| s.as_ref() == *p)
    })
}

#[inline]
fn validated_header_bytes(raw: &[u8]) -> Option<Box<[u8]>> {
    HeaderValue::from_bytes(raw)
        .ok()
        .map(|_| raw.to_vec().into_boxed_slice())
}

struct ScopedClaimSeed<'a, 's, 'p> {
    state: &'a mut EvalState<'s>,
    prefix: &'p [&'p str],
    at_root_builtin: bool,
}

impl<'a, 's, 'p> ScopedClaimSeed<'a, 's, 'p> {
    fn has_exact_hdr_or_assert(&self) -> (bool, bool) {
        let d = self.prefix.len();
        let p = self.state.policy;
        let hdr = p
            .claims_to_headers
            .iter()
            .any(|(cp, _)| cp.segments().len() == d && matches_prefix(cp, self.prefix));
        let asrt = p
            .assert_claims
            .iter()
            .any(|(cp, _)| cp.segments().len() == d && matches_prefix(cp, self.prefix));
        (hdr, asrt)
    }

    fn apply_scalar_bytes(&mut self, raw: &[u8]) {
        let d = self.prefix.len();
        for (idx, (path, expected)) in self.state.policy.assert_claims.iter().enumerate() {
            if path.segments().len() == d && matches_prefix(path, self.prefix) {
                self.state.set_assert(idx, expected.as_bytes() == raw);
            }
        }
        let mut cached: Option<Option<Box<[u8]>>> = None;
        for (idx, (path, _)) in self.state.policy.claims_to_headers.iter().enumerate() {
            if path.segments().len() == d && matches_prefix(path, self.prefix) {
                let bytes = cached.get_or_insert_with(|| validated_header_bytes(raw));
                self.state.header_slots[idx] = bytes.clone();
            }
        }
    }

    fn set_invalid_root_builtin(&mut self) {
        if self.at_root_builtin && self.prefix.len() == 1 {
            match self.prefix[0] {
                "exp" => self.state.exp = Some(Err(JwtVerifyError::InvalidNumericDate)),
                "nbf" => self.state.nbf = Some(Err(JwtVerifyError::InvalidNumericDate)),
                "iss" => self.state.iss_matched = Some(false),
                "aud" => self.state.aud_matched = Some(false),
                _ => {}
            }
        }
    }

    fn clear_exact_targets(&mut self) {
        let d = self.prefix.len();
        for (idx, (path, _)) in self.state.policy.assert_claims.iter().enumerate() {
            if path.segments().len() == d && matches_prefix(path, self.prefix) {
                self.state.set_assert(idx, false);
            }
        }
        for (idx, (path, _)) in self.state.policy.claims_to_headers.iter().enumerate() {
            if path.segments().len() == d && matches_prefix(path, self.prefix) {
                self.state.header_slots[idx] = None;
            }
        }
    }
}

impl<'de, 'a, 's, 'p> DeserializeSeed<'de> for ScopedClaimSeed<'a, 's, 'p> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<(), D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(self)
    }
}

impl<'de, 'a, 's, 'p> Visitor<'de> for ScopedClaimSeed<'a, 's, 'p> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON claim value")
    }

    #[inline]
    fn visit_bool<E>(mut self, v: bool) -> Result<(), E> {
        self.set_invalid_root_builtin();
        self.apply_scalar_bytes(if v { b"true" } else { b"false" });
        Ok(())
    }

    #[inline]
    fn visit_i64<E>(mut self, v: i64) -> Result<(), E> {
        if self.at_root_builtin && self.prefix.len() == 1 {
            let clamped = if v <= 0 { 0 } else { v as u64 };
            match self.prefix[0] {
                "exp" => self.state.exp = Some(Ok(clamped)),
                "nbf" => self.state.nbf = Some(Ok(clamped)),
                "iss" => self.state.iss_matched = Some(false),
                "aud" => self.state.aud_matched = Some(false),
                _ => {}
            }
        }
        let mut buf = [0u8; 21];
        let ascii = format_i64_ascii(v, &mut buf);
        self.apply_scalar_bytes(ascii);
        Ok(())
    }

    #[inline]
    fn visit_u64<E>(mut self, v: u64) -> Result<(), E> {
        if self.at_root_builtin && self.prefix.len() == 1 {
            match self.prefix[0] {
                "exp" => self.state.exp = Some(Ok(v)),
                "nbf" => self.state.nbf = Some(Ok(v)),
                "iss" => self.state.iss_matched = Some(false),
                "aud" => self.state.aud_matched = Some(false),
                _ => {}
            }
        }
        let mut buf = [0u8; 20];
        let ascii = format_u64_ascii(v, &mut buf);
        self.apply_scalar_bytes(ascii);
        Ok(())
    }

    #[inline]
    fn visit_f64<E>(mut self, v: f64) -> Result<(), E> {
        if self.at_root_builtin && self.prefix.len() == 1 {
            match self.prefix[0] {
                "exp" => self.state.exp = Some(numeric_date_from_f64(v, false)),
                "nbf" => self.state.nbf = Some(numeric_date_from_f64(v, true)),
                "iss" => self.state.iss_matched = Some(false),
                "aud" => self.state.aud_matched = Some(false),
                _ => {}
            }
        }
        if let Some(num) = serde_json::Number::from_f64(v) {
            let s = num.to_string();
            self.apply_scalar_bytes(s.as_bytes());
        } else {
            self.clear_exact_targets();
        }
        Ok(())
    }

    #[inline]
    fn visit_str<E>(mut self, v: &str) -> Result<(), E> {
        if self.at_root_builtin && self.prefix.len() == 1 {
            match self.prefix[0] {
                "exp" => self.state.exp = Some(Err(JwtVerifyError::InvalidNumericDate)),
                "nbf" => self.state.nbf = Some(Err(JwtVerifyError::InvalidNumericDate)),
                "iss" => {
                    self.state.iss_matched =
                        Some(self.state.policy.expected_issuer.is_some_and(|e| e == v));
                }
                "aud" => {
                    self.state.aud_matched =
                        Some(self.state.policy.expected_audience.is_some_and(|e| e == v));
                }
                _ => {}
            }
        }
        self.apply_scalar_bytes(v.as_bytes());
        Ok(())
    }

    #[inline]
    fn visit_unit<E>(mut self) -> Result<(), E> {
        self.set_invalid_root_builtin();
        self.clear_exact_targets();
        Ok(())
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<(), A::Error>
    where
        A: SeqAccess<'de>,
    {
        let d = self.prefix.len();
        let (need_hdr, need_assert) = self.has_exact_hdr_or_assert();
        let need_aud = self.at_root_builtin
            && d == 1
            && self.state.policy.expected_audience.is_some()
            && self.prefix[0] == "aud";

        if self.at_root_builtin && d == 1 {
            match self.prefix[0] {
                "exp" => self.state.exp = Some(Err(JwtVerifyError::InvalidNumericDate)),
                "nbf" => self.state.nbf = Some(Err(JwtVerifyError::InvalidNumericDate)),
                "iss" => self.state.iss_matched = Some(false),
                _ => {}
            }
        }

        if !need_hdr && !need_assert && !need_aud {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            return Ok(());
        }

        let mut aud_ok = false;
        let expected_aud = self.state.policy.expected_audience.unwrap_or("");
        let mut hdr_buf = String::new();

        for (idx, (path, _)) in self.state.policy.assert_claims.iter().enumerate() {
            if path.segments().len() == d && matches_prefix(path, self.prefix) {
                self.state.set_assert(idx, false);
            }
        }

        while let Some(()) = seq.next_element_seed(SeqItemSeed {
            need_hdr,
            hdr_buf: &mut hdr_buf,
            need_aud,
            expected_aud,
            aud_ok: &mut aud_ok,
            state: self.state,
            prefix: self.prefix,
        })? {}

        if need_aud {
            self.state.aud_matched = Some(aud_ok);
        }
        if need_hdr {
            let hdr_val = (!hdr_buf.is_empty())
                .then(|| validated_header_bytes(hdr_buf.as_bytes()))
                .flatten();
            for (idx, (path, _)) in self.state.policy.claims_to_headers.iter().enumerate() {
                if path.segments().len() == d && matches_prefix(path, self.prefix) {
                    self.state.header_slots[idx] = hdr_val.clone();
                }
            }
        }
        Ok(())
    }

    fn visit_map<A>(mut self, mut map: A) -> Result<(), A::Error>
    where
        A: MapAccess<'de>,
    {
        self.set_invalid_root_builtin();
        self.clear_exact_targets();

        while let Some(key) = map.next_key_seed(BorrowKeySeed)? {
            let k = key.as_ref();
            let p = self.state.policy;
            let has_nested = has_prefix_or_terminal(p.claims_to_headers, self.prefix, k)
                || has_prefix_or_terminal(p.assert_claims, self.prefix, k);
            if !has_nested {
                map.next_value::<IgnoredAny>()?;
                continue;
            }
            if self.prefix.len() < 8 {
                let mut stack_prefix = [""; 9];
                stack_prefix[..self.prefix.len()].copy_from_slice(self.prefix);
                stack_prefix[self.prefix.len()] = k;
                map.next_value_seed(ScopedClaimSeed {
                    state: self.state,
                    prefix: &stack_prefix[..=self.prefix.len()],
                    at_root_builtin: false,
                })?;
            } else {
                let mut next_prefix = Vec::with_capacity(self.prefix.len() + 1);
                next_prefix.extend_from_slice(self.prefix);
                next_prefix.push(k);
                map.next_value_seed(ScopedClaimSeed {
                    state: self.state,
                    prefix: &next_prefix,
                    at_root_builtin: false,
                })?;
            }
        }
        Ok(())
    }
}

struct SeqItemSeed<'a, 's, 'p, 'b> {
    need_hdr: bool,
    hdr_buf: &'b mut String,
    need_aud: bool,
    expected_aud: &'b str,
    aud_ok: &'b mut bool,
    state: &'a mut EvalState<'s>,
    prefix: &'p [&'p str],
}

impl SeqItemSeed<'_, '_, '_, '_> {
    fn check_assert_scalar(&mut self, val: &str) {
        let d = self.prefix.len();
        for (idx, (path, expected)) in self.state.policy.assert_claims.iter().enumerate() {
            if path.segments().len() == d
                && matches_prefix(path, self.prefix)
                && expected.as_ref() == val
            {
                self.state.set_assert(idx, true);
            }
        }
    }
}

impl<'de> DeserializeSeed<'de> for SeqItemSeed<'_, '_, '_, '_> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<(), D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for SeqItemSeed<'_, '_, '_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON array item")
    }

    fn visit_str<E>(mut self, v: &str) -> Result<(), E> {
        if self.need_aud && v == self.expected_aud {
            *self.aud_ok = true;
        }
        if self.need_hdr {
            if !self.hdr_buf.is_empty() {
                self.hdr_buf.push_str(", ");
            }
            self.hdr_buf.push_str(v);
        }
        self.check_assert_scalar(v);
        Ok(())
    }

    fn visit_u64<E>(mut self, v: u64) -> Result<(), E> {
        let mut buf = [0u8; 20];
        let s = std::str::from_utf8(format_u64_ascii(v, &mut buf)).unwrap_or("");
        if self.need_hdr {
            if !self.hdr_buf.is_empty() {
                self.hdr_buf.push_str(", ");
            }
            self.hdr_buf.push_str(s);
        }
        self.check_assert_scalar(s);
        Ok(())
    }

    fn visit_i64<E>(mut self, v: i64) -> Result<(), E> {
        let mut buf = [0u8; 21];
        let s = std::str::from_utf8(format_i64_ascii(v, &mut buf)).unwrap_or("");
        if self.need_hdr {
            if !self.hdr_buf.is_empty() {
                self.hdr_buf.push_str(", ");
            }
            self.hdr_buf.push_str(s);
        }
        self.check_assert_scalar(s);
        Ok(())
    }

    fn visit_f64<E>(mut self, v: f64) -> Result<(), E> {
        if let Some(num) = serde_json::Number::from_f64(v) {
            let s = num.to_string();
            if self.need_hdr {
                if !self.hdr_buf.is_empty() {
                    self.hdr_buf.push_str(", ");
                }
                self.hdr_buf.push_str(&s);
            }
            self.check_assert_scalar(&s);
        }
        Ok(())
    }

    fn visit_bool<E>(mut self, v: bool) -> Result<(), E> {
        self.check_assert_scalar(if v { "true" } else { "false" });
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<(), A::Error>
    where
        A: SeqAccess<'de>,
    {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(())
    }

    fn visit_map<A>(self, mut map: A) -> Result<(), A::Error>
    where
        A: MapAccess<'de>,
    {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(())
    }
}

#[inline]
fn numeric_date_from_f64(f: f64, ceil: bool) -> Result<u64, JwtVerifyError> {
    if !f.is_finite() {
        return Err(JwtVerifyError::InvalidNumericDate);
    }
    if f <= 0.0 {
        return Ok(0);
    }
    if f >= u64::MAX as f64 {
        return Ok(u64::MAX);
    }
    Ok(if ceil {
        f.ceil() as u64
    } else {
        f.floor() as u64
    })
}

struct NumericDateSeed {
    ceil: bool,
}

impl<'de> DeserializeSeed<'de> for NumericDateSeed {
    type Value = Result<u64, JwtVerifyError>;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for NumericDateSeed {
    type Value = Result<u64, JwtVerifyError>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RFC 7519 NumericDate")
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Err(JwtVerifyError::InvalidNumericDate))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
        Ok(Ok(v))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
        Ok(Ok(if v <= 0 { 0 } else { v as u64 }))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
        Ok(numeric_date_from_f64(v, self.ceil))
    }
    fn visit_bool<E>(self, _v: bool) -> Result<Self::Value, E> {
        Ok(Err(JwtVerifyError::InvalidNumericDate))
    }
    fn visit_str<E>(self, _v: &str) -> Result<Self::Value, E> {
        Ok(Err(JwtVerifyError::InvalidNumericDate))
    }
    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Err(JwtVerifyError::InvalidNumericDate))
    }
    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Err(JwtVerifyError::InvalidNumericDate))
    }
}

struct ExactStrMatchSeed<'a> {
    expected: &'a str,
}

impl<'de> DeserializeSeed<'de> for ExactStrMatchSeed<'_> {
    type Value = bool;

    fn deserialize<D>(self, deserializer: D) -> Result<bool, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ExactStrMatchSeed<'_> {
    type Value = bool;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON string")
    }

    fn visit_str<E>(self, v: &str) -> Result<bool, E> {
        Ok(v == self.expected)
    }
    fn visit_bool<E>(self, _v: bool) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_i64<E>(self, _v: i64) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_u64<E>(self, _v: u64) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_f64<E>(self, _v: f64) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_unit<E>(self) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_seq<A>(self, mut seq: A) -> Result<bool, A::Error>
    where
        A: SeqAccess<'de>,
    {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(false)
    }
    fn visit_map<A>(self, mut map: A) -> Result<bool, A::Error>
    where
        A: MapAccess<'de>,
    {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(false)
    }
}

struct AudMatchSeed<'a> {
    expected: &'a str,
}

impl<'de> DeserializeSeed<'de> for AudMatchSeed<'_> {
    type Value = bool;

    fn deserialize<D>(self, deserializer: D) -> Result<bool, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for AudMatchSeed<'_> {
    type Value = bool;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JWT aud string or array")
    }

    fn visit_str<E>(self, v: &str) -> Result<bool, E> {
        Ok(v == self.expected)
    }
    fn visit_seq<A>(self, mut seq: A) -> Result<bool, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut hit = false;
        while let Some(elem_hit) = seq.next_element_seed(ExactStrMatchSeed {
            expected: self.expected,
        })? {
            if elem_hit {
                hit = true;
            }
        }
        Ok(hit)
    }
    fn visit_bool<E>(self, _v: bool) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_i64<E>(self, _v: i64) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_u64<E>(self, _v: u64) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_f64<E>(self, _v: f64) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_unit<E>(self) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_map<A>(self, mut map: A) -> Result<bool, A::Error>
    where
        A: MapAccess<'de>,
    {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eval_claims_strict_dates_and_object_root() {
        let claims = vec![
            (
                ClaimPath::compile("profile.tenant_id"),
                HeaderKey::from_static("x-tenant"),
            ),
            (
                ClaimPath::compile("roles"),
                HeaderKey::from_static("x-roles"),
            ),
        ];
        let asserts = vec![(ClaimPath::compile("roles"), "admin".into())];
        let policy = ClaimEvalPolicy {
            validate_exp: true,
            clock_skew_secs: 10,
            expected_issuer: Some("https://idp.aurora.local"),
            expected_audience: Some("aurora"),
            claims_to_headers: &claims,
            assert_claims: &asserts,
        };

        let ok_payload = br#"{"iss":"https://idp.aurora.local","aud":["other","aurora"],"exp":1000,"nbf":990,"profile":{"tenant_id":"t1"},"roles":["admin","ops"]}"#;
        let res = eval_jwt_payload_streaming(ok_payload, &policy, 1009).unwrap();
        assert_eq!(res.exp_epoch_secs, 1010);
        let proj = res.projected_claims.unwrap();
        assert_eq!(proj[0], (0, b"t1".to_vec().into_boxed_slice()));
        assert_eq!(proj[1], (1, b"admin, ops".to_vec().into_boxed_slice()));

        assert_eq!(
            eval_jwt_payload_streaming(ok_payload, &policy, 1010).err(),
            Some(JwtVerifyError::TokenExpired)
        );

        let null_nbf = br#"{"sub":"u","nbf":null}"#;
        let loose = ClaimEvalPolicy {
            validate_exp: false,
            clock_skew_secs: 0,
            expected_issuer: None,
            expected_audience: None,
            claims_to_headers: &[],
            assert_claims: &[],
        };
        assert_eq!(
            eval_jwt_payload_streaming(null_nbf, &loose, 1000).err(),
            Some(JwtVerifyError::InvalidNumericDate)
        );
        assert_eq!(
            eval_jwt_payload_streaming(br#"[1,2,3]"#, &loose, 1000).err(),
            Some(JwtVerifyError::MalformedToken)
        );
    }
}
