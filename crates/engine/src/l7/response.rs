//! Layer 7 HTTP Response Models (`aurora_engine::l7::response`).
//!
//! ```text
//!   Ingress short-circuit ──► Action::Respond(LocalResponse { status, version, body })
//!                             (reply headers emitted on req.headers via HEADER_FLAG_BYPASS)
//!   Egress upstream path  ──► L7Response<'a> { status, version, headers: HeaderView<'a>, body }
//! ```

use http::{StatusCode, Version};

use super::request::Body;
use crate::header::{HeaderLookupKey, HeaderView};

/// Lightweight ingress short-circuit response returned via `Action::Respond`.
/// Response headers for this reply live in the phase `HeaderOpBuf` with `HEADER_FLAG_BYPASS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalResponse {
    pub status: StatusCode,
    pub version: Version,
    pub body: Body,
}

impl LocalResponse {
    #[inline]
    pub fn new(status: StatusCode, version: Version, body: Body) -> Self {
        Self {
            status,
            version,
            body,
        }
    }

    #[inline]
    pub fn empty(status: StatusCode) -> Self {
        Self {
            status,
            version: Version::HTTP_11,
            body: Body::Empty,
        }
    }

    #[inline]
    pub fn from_bytes(status: StatusCode, bytes: impl Into<bytes::Bytes>) -> Self {
        Self {
            status,
            version: Version::HTTP_11,
            body: Body::Bytes(bytes.into()),
        }
    }
}

/// Egress HTTP response view pairing borrowed upstream headers with directive mutations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct L7Response<'a> {
    pub status: StatusCode,
    pub version: Version,
    pub headers: HeaderView<'a>,
    pub body: Body,
}

impl<'a> L7Response<'a> {
    #[inline]
    pub fn new(
        status: StatusCode,
        version: Version,
        headers: impl Into<HeaderView<'a>>,
        body: Body,
    ) -> Self {
        Self {
            status,
            version,
            headers: headers.into(),
            body,
        }
    }

    #[inline]
    pub fn empty(status: StatusCode) -> Self {
        Self {
            status,
            version: Version::HTTP_11,
            headers: HeaderView::empty(),
            body: Body::Empty,
        }
    }

    #[inline]
    pub fn from_bytes(status: StatusCode, bytes: impl Into<bytes::Bytes>) -> Self {
        Self {
            status,
            version: Version::HTTP_11,
            headers: HeaderView::empty(),
            body: Body::Bytes(bytes.into()),
        }
    }

    #[inline]
    pub fn with_headers(mut self, headers: impl Into<HeaderView<'a>>) -> Self {
        self.headers = headers.into();
        self
    }

    #[inline]
    pub fn with_header<K: HeaderLookupKey>(mut self, name: K, value: &[u8]) -> Self {
        self.headers.insert(name, value);
        self
    }
}
