//! Layer 7 HTTP Request & Body Model (`aurora_engine::l7::request`).

use bytes::Bytes;
use http::{Method, Uri, Version};

use crate::context::RequestState;
use crate::header::HeaderView;

#[derive(Clone, Default)]
pub enum Body {
    #[default]
    Empty,
    Bytes(Bytes),
}

impl Body {
    #[inline]
    pub fn from_bytes(bytes: impl Into<Bytes>) -> Self {
        Self::Bytes(bytes.into())
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Empty => true,
            Self::Bytes(b) => b.is_empty(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Bytes(b) => b.len(),
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Empty => &[],
            Self::Bytes(b) => b.as_ref(),
        }
    }

    #[inline]
    pub fn to_bytes(&self) -> Bytes {
        match self {
            Self::Empty => Bytes::new(),
            Self::Bytes(b) => b.clone(),
        }
    }
}

impl std::ops::Deref for Body {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl AsRef<[u8]> for Body {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl PartialEq for Body {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for Body {}

impl std::fmt::Debug for Body {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "Body::Empty"),
            Self::Bytes(b) => write!(f, "Body::Bytes({} bytes)", b.len()),
        }
    }
}

impl From<Bytes> for Body {
    #[inline]
    fn from(b: Bytes) -> Self {
        Self::Bytes(b)
    }
}

impl From<&'static [u8]> for Body {
    #[inline]
    fn from(s: &'static [u8]) -> Self {
        Self::Bytes(Bytes::from_static(s))
    }
}

impl From<Vec<u8>> for Body {
    #[inline]
    fn from(v: Vec<u8>) -> Self {
        Self::Bytes(Bytes::from(v))
    }
}

impl From<String> for Body {
    #[inline]
    fn from(s: String) -> Self {
        Self::Bytes(Bytes::from(s.into_bytes()))
    }
}

impl From<&'static str> for Body {
    #[inline]
    fn from(s: &'static str) -> Self {
        Self::Bytes(Bytes::from_static(s.as_bytes()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct L7Request<'a> {
    pub method: Method,
    pub uri: Uri,
    pub version: Version,
    pub headers: HeaderView<'a>,
    pub body: Body,
    /// True when dataplane capped `body` at ingress prefix limit (`content_length > body.len()`).
    pub body_truncated: bool,
    /// Optional streaming SHA-256 digest across full request body computed at FFI/C boundary.
    pub body_sha256: Option<[u8; 32]>,
    pub ingress_time_nanos: u64,
    pub state: RequestState,
}

impl<'a> L7Request<'a> {
    #[inline]
    pub fn new(
        method: Method,
        uri: Uri,
        version: Version,
        headers: impl Into<HeaderView<'a>>,
        body: Body,
    ) -> Self {
        let headers = headers.into();
        let ingress_time_nanos = headers.ingress_time_nanos;
        let state_method = crate::lut::HttpMethod::from_http_method(&method);
        Self {
            method,
            uri,
            version,
            headers,
            body,
            body_truncated: false,
            body_sha256: None,
            ingress_time_nanos,
            state: RequestState::default().with_method(state_method),
        }
    }

    /// Initializes an `L7Request` directly in caller storage so its `HeaderView` is never moved by value.
    ///
    /// # Safety
    /// `dst` must point to valid writable storage aligned for `L7Request<'a>`.
    #[inline]
    pub unsafe fn init_at(
        dst: *mut Self,
        method: Method,
        uri: Uri,
        version: Version,
        base_headers: &'a [crate::header::RawHeader<'a>],
        ingress_time_nanos: u64,
        body: Body,
    ) {
        let state_method = crate::lut::HttpMethod::from_http_method(&method);
        unsafe {
            std::ptr::addr_of_mut!((*dst).method).write(method);
            std::ptr::addr_of_mut!((*dst).uri).write(uri);
            std::ptr::addr_of_mut!((*dst).version).write(version);
            HeaderView::init_at(
                std::ptr::addr_of_mut!((*dst).headers),
                base_headers,
                ingress_time_nanos,
            );
            std::ptr::addr_of_mut!((*dst).body).write(body);
            std::ptr::addr_of_mut!((*dst).body_truncated).write(false);
            std::ptr::addr_of_mut!((*dst).body_sha256).write(None);
            std::ptr::addr_of_mut!((*dst).ingress_time_nanos).write(ingress_time_nanos);
            std::ptr::addr_of_mut!((*dst).state)
                .write(RequestState::default().with_method(state_method));
        }
    }

    #[inline(always)]
    pub fn ingress_time_sec(&self) -> u64 {
        self.ingress_time_nanos / 1_000_000_000
    }
}
