use std::borrow::Cow;
use std::sync::Arc;

use super::request::HttpVersion;
use crate::header::{HeaderView, RawHeader};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalBody {
    Static(&'static [u8]),
    Shared(Arc<[u8]>),
    Owned(Vec<u8>),
}

impl LocalBody {
    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.as_ref().is_empty()
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.as_ref().len()
    }
}

impl AsRef<[u8]> for LocalBody {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Static(s) => s,
            Self::Shared(a) => a,
            Self::Owned(v) => v,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalResponse {
    pub status: u16,
    pub body: LocalBody,
}

impl LocalResponse {
    #[inline(always)]
    pub const fn empty(status: u16) -> Self {
        Self {
            status,
            body: LocalBody::Static(&[]),
        }
    }

    #[inline(always)]
    pub const fn from_static(status: u16, body: &'static [u8]) -> Self {
        Self {
            status,
            body: LocalBody::Static(body),
        }
    }

    #[inline(always)]
    pub fn from_shared(status: u16, body: Arc<[u8]>) -> Self {
        Self {
            status,
            body: LocalBody::Shared(body),
        }
    }

    #[inline(always)]
    pub fn from_vec(status: u16, body: Vec<u8>) -> Self {
        Self {
            status,
            body: LocalBody::Owned(body),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct L7Response<'a> {
    pub status: u16,
    pub version: HttpVersion,
    pub headers: HeaderView<'a>,
    pub body: Cow<'a, [u8]>,
}

impl<'a> L7Response<'a> {
    #[inline]
    pub fn new(
        status: u16,
        version: HttpVersion,
        headers: impl Into<HeaderView<'a>>,
        body: Cow<'a, [u8]>,
    ) -> Self {
        Self {
            status,
            version,
            headers: headers.into(),
            body,
        }
    }

    #[inline]
    pub fn empty(status: u16) -> Self {
        Self {
            status,
            version: HttpVersion::Http11,
            headers: HeaderView::empty(),
            body: Cow::Borrowed(&[]),
        }
    }

    /// # Safety
    /// `dst` must point to valid writable storage aligned for `L7Response<'a>`.
    #[inline]
    pub unsafe fn init_at(
        dst: *mut Self,
        status: u16,
        version: HttpVersion,
        base_headers: &'a [RawHeader<'a>],
        body: &'a [u8],
    ) {
        // SAFETY: Caller guarantees `dst` is valid and aligned for `L7Response<'a>`.
        unsafe {
            std::ptr::addr_of_mut!((*dst).status).write(status);
            std::ptr::addr_of_mut!((*dst).version).write(version);
            HeaderView::init_at(std::ptr::addr_of_mut!((*dst).headers), base_headers);
            std::ptr::addr_of_mut!((*dst).body).write(Cow::Borrowed(body));
        }
    }
}
