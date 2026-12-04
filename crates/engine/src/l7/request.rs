use crate::context::RequestState;
use crate::header::{HeaderView, RawHeader};
use crate::lut::HttpMethod;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum HttpVersion {
    #[default]
    Unknown = 0,
    Http11 = 1,
    Http2 = 2,
    Http3 = 3,
}

impl HttpVersion {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Http11,
            2 => Self::Http2,
            3 => Self::Http3,
            _ => Self::Unknown,
        }
    }
}

pub struct L7RequestInit<'a> {
    pub method: HttpMethod,
    pub version: HttpVersion,
    pub host: &'a [u8],
    pub path: &'a [u8],
    pub query: &'a [u8],
    pub base_headers: &'a [RawHeader<'a>],
    pub body: &'a [u8],
    pub state: RequestState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewrittenUri {
    pub bytes: Vec<u8>,
    pub path_len: usize,
}

impl RewrittenUri {
    #[inline(always)]
    pub fn path(&self) -> &[u8] {
        &self.bytes[..self.path_len]
    }

    #[inline(always)]
    pub fn query(&self) -> &[u8] {
        &self.bytes[self.path_len..]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct L7Request<'a> {
    pub method: HttpMethod,
    pub version: HttpVersion,
    pub host: &'a [u8],
    pub path: &'a [u8],
    pub query: &'a [u8],
    pub rewrite_uri: Option<RewrittenUri>,
    pub headers: HeaderView<'a>,
    pub body: &'a [u8],
    pub content_length: u64,
    pub body_chunked: bool,
    pub body_truncated: bool,
    pub body_sha256: Option<[u8; 32]>,
    pub state: RequestState,
}

impl<'a> L7Request<'a> {
    #[inline]
    pub fn new(
        method: HttpMethod,
        path: &'a [u8],
        version: HttpVersion,
        headers: impl Into<HeaderView<'a>>,
        body: &'a [u8],
    ) -> Self {
        let mut state = RequestState::new(0);
        state.method = method;
        Self {
            method,
            version,
            host: &[],
            path,
            query: &[],
            rewrite_uri: None,
            headers: headers.into(),
            body,
            content_length: 0,
            body_chunked: false,
            body_truncated: false,
            body_sha256: None,
            state,
        }
    }

    /// # Safety
    /// `dst` must point to valid writable storage aligned for `L7Request<'a>`.
    #[inline]
    pub unsafe fn init_at(dst: *mut Self, init: L7RequestInit<'a>) {
        // SAFETY: Caller guarantees `dst` is valid and aligned for `L7Request<'a>`.
        unsafe {
            std::ptr::addr_of_mut!((*dst).method).write(init.method);
            std::ptr::addr_of_mut!((*dst).version).write(init.version);
            std::ptr::addr_of_mut!((*dst).host).write(init.host);
            std::ptr::addr_of_mut!((*dst).path).write(init.path);
            std::ptr::addr_of_mut!((*dst).query).write(init.query);
            std::ptr::addr_of_mut!((*dst).rewrite_uri).write(None);
            HeaderView::init_at(std::ptr::addr_of_mut!((*dst).headers), init.base_headers);
            std::ptr::addr_of_mut!((*dst).body).write(init.body);
            std::ptr::addr_of_mut!((*dst).content_length).write(0);
            std::ptr::addr_of_mut!((*dst).body_chunked).write(false);
            std::ptr::addr_of_mut!((*dst).body_truncated).write(false);
            std::ptr::addr_of_mut!((*dst).body_sha256).write(None);
            std::ptr::addr_of_mut!((*dst).state).write(init.state);
        }
    }
}
