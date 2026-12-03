use crate::abi::{
    AURORA_HEADER_OP_SET, AURORA_MAX_HEADERS, AuroraAllocFn, AuroraHeader,
};
use aurora_engine::header::{HEADER_OP_REMOVE, HeaderDirectiveItem, RawHeader};
use aurora_observability::global_metrics_ref;
use libc::c_void;
use std::mem::MaybeUninit;
use std::slice;

pub(crate) const AURORA_RAW_HEADER_STACK_CAP: usize = AURORA_MAX_HEADERS + 4;

#[cold]
#[inline(never)]
pub(crate) fn record_ffi_error() {
    global_metrics_ref().ffi_error();
}

#[cold]
#[inline(never)]
pub(crate) fn fallback_unix_nanos() -> u64 {
    aurora_engine::clock::now_unix_nanos()
}

#[inline(always)]
pub(crate) unsafe fn c_slice<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: Caller guarantees `ptr` is readable for `len` bytes for lifetime `'a`.
        unsafe { slice::from_raw_parts(ptr, len) }
    }
}

#[inline]
pub(crate) unsafe fn alloc_and_copy(
    ctx: *mut c_void,
    alloc_fn: Option<AuroraAllocFn>,
    bytes: &[u8],
) -> Result<(*const u8, usize), ()> {
    if bytes.is_empty() {
        return Ok((std::ptr::null(), 0));
    }
    let Some(alloc) = alloc_fn else {
        return Err(());
    };
    // SAFETY: `alloc` follows the `AuroraAllocFn` contract for `ctx`.
    let dst = unsafe { alloc(ctx, bytes.len()) };
    if dst.is_null() {
        return Err(());
    }
    // SAFETY: `dst` points to `bytes.len()` freshly allocated writable bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
    }
    Ok((dst as *const u8, bytes.len()))
}

pub(crate) struct DropInPlace<T>(pub(crate) *mut T);

impl<T> Drop for DropInPlace<T> {
    #[inline(always)]
    fn drop(&mut self) {
        // SAFETY: Guard is constructed only after `self.0` has been fully initialized.
        unsafe { std::ptr::drop_in_place(self.0) };
    }
}

#[repr(C)]
pub(crate) struct RawHeaderStorage<'a> {
    overflow: Vec<RawHeader<'a>>,
    stack_len: usize,
    stack: [MaybeUninit<RawHeader<'a>>; AURORA_RAW_HEADER_STACK_CAP],
}

impl<'a> RawHeaderStorage<'a> {
    #[inline(always)]
    pub(crate) unsafe fn init_at(dst: *mut Self) {
        // SAFETY: `dst` is valid and aligned for `RawHeaderStorage`; `stack` stays uninit.
        unsafe {
            std::ptr::addr_of_mut!((*dst).overflow).write(Vec::new());
            std::ptr::addr_of_mut!((*dst).stack_len).write(0);
        }
    }

    #[inline]
    pub(crate) unsafe fn load(&mut self, ptr: *const AuroraHeader, count: u32) {
        let total = count as usize;
        if ptr.is_null() || total == 0 {
            return;
        }
        // SAFETY: Caller guarantees `ptr` points to `total` initialized `AuroraHeader` entries.
        let items = unsafe { slice::from_raw_parts(ptr, total) };
        if total <= AURORA_RAW_HEADER_STACK_CAP {
            let mut out_len = 0usize;
            for h in items {
                let name = unsafe { c_slice(h.name, h.name_len as usize) };
                if name.is_empty() {
                    continue;
                }
                let lowcase = if h.lowcase_name.is_null() {
                    &[][..]
                } else {
                    // SAFETY: Non-null `lowcase_name` shares `name.len()` per NGINX header contract.
                    unsafe { slice::from_raw_parts(h.lowcase_name, name.len()) }
                };
                let value = unsafe { c_slice(h.value, h.value_len as usize) };
                self.stack[out_len].write(RawHeader::with_lowcase(name, lowcase, value));
                out_len += 1;
            }
            self.stack_len = out_len;
        } else {
            self.load_overflow(items);
        }
    }

    #[cold]
    #[inline(never)]
    fn load_overflow(&mut self, items: &[AuroraHeader]) {
        self.overflow.reserve(items.len().saturating_add(4));
        for h in items {
            let name = unsafe { c_slice(h.name, h.name_len as usize) };
            if name.is_empty() {
                continue;
            }
            let lowcase = if h.lowcase_name.is_null() {
                &[][..]
            } else {
                // SAFETY: Non-null `lowcase_name` shares `name.len()` per NGINX header contract.
                unsafe { slice::from_raw_parts(h.lowcase_name, name.len()) }
            };
            let value = unsafe { c_slice(h.value, h.value_len as usize) };
            self.overflow
                .push(RawHeader::with_lowcase(name, lowcase, value));
        }
    }

    #[inline]
    pub(crate) fn push_synthetic(&mut self, lower_name: &'static [u8], value: &'a [u8]) {
        if value.is_empty() {
            return;
        }
        for h in self.as_slice() {
            if h.lowcase_name.len() == lower_name.len() {
                if h.lowcase_name == lower_name {
                    return;
                }
            } else if h.name.len() == lower_name.len() && h.name.eq_ignore_ascii_case(lower_name) {
                return;
            }
        }
        let rh = RawHeader::with_lowcase(lower_name, lower_name, value);
        if self.overflow.is_empty() && self.stack_len < AURORA_RAW_HEADER_STACK_CAP {
            self.stack[self.stack_len].write(rh);
            self.stack_len += 1;
        } else {
            self.push_synthetic_overflow(rh);
        }
    }

    #[cold]
    #[inline(never)]
    fn push_synthetic_overflow(&mut self, rh: RawHeader<'a>) {
        if self.overflow.is_empty() && self.stack_len > 0 {
            self.overflow.reserve(self.stack_len.saturating_add(4));
            for slot in &self.stack[..self.stack_len] {
                // SAFETY: `self.stack[..self.stack_len]` slots are initialized `Copy` `RawHeader`s.
                self.overflow.push(unsafe { *slot.assume_init_ref() });
            }
            self.stack_len = 0;
        }
        self.overflow.push(rh);
    }

    #[inline(always)]
    pub(crate) fn as_slice(&self) -> &[RawHeader<'a>] {
        if self.overflow.is_empty() {
            // SAFETY: First `self.stack_len` elements of `self.stack` were written by `load`/`push_synthetic`.
            unsafe {
                slice::from_raw_parts(self.stack.as_ptr().cast::<RawHeader<'a>>(), self.stack_len)
            }
        } else {
            self.overflow.as_slice()
        }
    }
}

pub(crate) unsafe fn emit_directives<'a>(
    ctx: *mut c_void,
    alloc_fn: Option<AuroraAllocFn>,
    iter: impl Iterator<Item = HeaderDirectiveItem<'a>>,
    dst: &mut [AuroraHeader; AURORA_MAX_HEADERS],
    count_out: &mut u32,
) -> Result<(), ()> {
    let mut n = 0usize;
    for item in iter {
        if n >= AURORA_MAX_HEADERS || item.name.is_empty() {
            *count_out = 0;
            return Err(());
        }
        let Ok(name_len) = u32::try_from(item.name.len()) else {
            *count_out = 0;
            return Err(());
        };
        let Ok((np, _)) = (unsafe { alloc_and_copy(ctx, alloc_fn, item.name) }) else {
            *count_out = 0;
            return Err(());
        };
        let (vp, value_len) = if item.op == HEADER_OP_REMOVE {
            (std::ptr::null(), 0u32)
        } else {
            let Ok(vlen) = u32::try_from(item.value.len()) else {
                *count_out = 0;
                return Err(());
            };
            let Ok((p, _)) = (unsafe { alloc_and_copy(ctx, alloc_fn, item.value) }) else {
                *count_out = 0;
                return Err(());
            };
            (p, vlen)
        };
        dst[n] = AuroraHeader {
            name: np,
            value: vp,
            lowcase_name: np,
            name_len,
            value_len,
            op: item.op,
            _pad: [0; 3],
        };
        n += 1;
    }
    *count_out = n as u32;
    Ok(())
}

#[inline(never)]
pub(crate) unsafe fn emit_single_header(
    ctx: *mut c_void,
    alloc_fn: Option<AuroraAllocFn>,
    name: &[u8],
    val: &[u8],
    dst: &mut [AuroraHeader; AURORA_MAX_HEADERS],
    count_out: &mut u32,
) {
    let (Ok(name_len), Ok(value_len)) = (u32::try_from(name.len()), u32::try_from(val.len()))
    else {
        return;
    };
    let Ok((np, _)) = (unsafe { alloc_and_copy(ctx, alloc_fn, name) }) else {
        return;
    };
    if np.is_null() {
        return;
    }
    let Ok((vp, _)) = (unsafe { alloc_and_copy(ctx, alloc_fn, val) }) else {
        return;
    };
    dst[0] = AuroraHeader {
        name: np,
        value: vp,
        lowcase_name: np,
        name_len,
        value_len,
        op: AURORA_HEADER_OP_SET,
        _pad: [0; 3],
    };
    *count_out = 1;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::{AURORA_HEADER_OP_ADD, AURORA_HEADER_OP_REMOVE};
    use aurora_engine::header::HeaderView;

    unsafe extern "C" fn vec_alloc(ctx: *mut c_void, len: usize) -> *mut u8 {
        let arena = unsafe { &mut *(ctx as *mut Vec<Vec<u8>>) };
        let mut buf = vec![0u8; len];
        let ptr = buf.as_mut_ptr();
        arena.push(buf);
        ptr
    }

    #[test]
    fn raw_header_storage_and_directives() {
        let in_hdrs = [
            AuroraHeader {
                name: b"X-Tenant-Id".as_ptr(),
                value: b"acme".as_ptr(),
                lowcase_name: b"x-tenant-id".as_ptr(),
                name_len: 11,
                value_len: 4,
                op: AURORA_HEADER_OP_SET,
                _pad: [0; 3],
            },
            AuroraHeader {
                name: b"X-Fallback".as_ptr(),
                value: b"yes".as_ptr(),
                lowcase_name: std::ptr::null(),
                name_len: 10,
                value_len: 3,
                op: AURORA_HEADER_OP_SET,
                _pad: [0; 3],
            },
        ];

        let mut slot = MaybeUninit::<RawHeaderStorage<'_>>::uninit();
        unsafe { RawHeaderStorage::init_at(slot.as_mut_ptr()) };
        let _guard = DropInPlace(slot.as_mut_ptr());
        let storage = unsafe { slot.assume_init_mut() };
        unsafe { storage.load(in_hdrs.as_ptr(), 2) };
        storage.push_synthetic(b"x-tenant-id", b"ignored");
        storage.push_synthetic(b"host", b"api.local");

        let mut view = HeaderView::new(storage.as_slice());
        assert_eq!(view.get("x-tenant-id"), Some(&b"acme"[..]));
        assert_eq!(view.get("X-FALLBACK"), Some(&b"yes"[..]));
        assert_eq!(view.get("host"), Some(&b"api.local"[..]));

        view.insert("x-tag", b"v1");
        view.append("x-tag", b"v2");
        view.remove("x-fallback");
        view.insert_bypass("retry-after", b"60");

        let mut arena: Vec<Vec<u8>> = Vec::new();
        let mut out_hdrs = [AuroraHeader::default(); AURORA_MAX_HEADERS];
        let mut out_cnt = 0u32;

        unsafe {
            emit_directives(
                (&raw mut arena).cast(),
                Some(vec_alloc),
                view.non_bypass_directives(),
                &mut out_hdrs,
                &mut out_cnt,
            )
            .unwrap();
        }
        assert_eq!(out_cnt, 3);
        unsafe {
            assert_eq!(c_slice(out_hdrs[0].name, out_hdrs[0].name_len as usize), b"x-tag");
            assert_eq!(out_hdrs[0].op, AURORA_HEADER_OP_SET);
            assert_eq!(out_hdrs[1].op, AURORA_HEADER_OP_ADD);
            assert_eq!(out_hdrs[2].op, AURORA_HEADER_OP_REMOVE);
            assert!(out_hdrs[2].value.is_null());
        }
    }

    #[test]
    fn raw_header_storage_overflow() {
        let names: Vec<Vec<u8>> = (0..70).map(|i| format!("x-pad-{i}").into_bytes()).collect();
        let hdrs: Vec<AuroraHeader> = names
            .iter()
            .enumerate()
            .map(|(i, n)| AuroraHeader {
                name: n.as_ptr(),
                value: if i == 69 { b"critical".as_ptr() } else { b"v".as_ptr() },
                lowcase_name: n.as_ptr(),
                name_len: n.len() as u32,
                value_len: if i == 69 { 8 } else { 1 },
                op: AURORA_HEADER_OP_SET,
                _pad: [0; 3],
            })
            .collect();

        let mut slot = MaybeUninit::<RawHeaderStorage<'_>>::uninit();
        unsafe { RawHeaderStorage::init_at(slot.as_mut_ptr()) };
        let _guard = DropInPlace(slot.as_mut_ptr());
        let storage = unsafe { slot.assume_init_mut() };
        unsafe { storage.load(hdrs.as_ptr(), hdrs.len() as u32) };
        let view = HeaderView::new(storage.as_slice());
        assert_eq!(view.get("x-pad-69"), Some(b"critical".as_slice()));
    }

    #[test]
    fn emit_directives_bounds_and_oom() {
        let names: Vec<String> = (0..=AURORA_MAX_HEADERS).map(|i| format!("x-d-{i}")).collect();
        let mut view = HeaderView::new(&[]);
        for name in &names {
            view.insert(name.as_str(), b"v");
        }
        let mut arena: Vec<Vec<u8>> = Vec::new();
        let mut out_hdrs = [AuroraHeader::default(); AURORA_MAX_HEADERS];
        let mut out_cnt = 0u32;

        let overflow = unsafe {
            emit_directives(
                (&raw mut arena).cast(),
                Some(vec_alloc),
                view.non_bypass_directives(),
                &mut out_hdrs,
                &mut out_cnt,
            )
        };
        assert!(overflow.is_err());
        assert_eq!(out_cnt, 0);

        unsafe extern "C" fn null_alloc(_ctx: *mut c_void, _len: usize) -> *mut u8 {
            std::ptr::null_mut()
        }
        let mut small = HeaderView::new(&[]);
        small.remove("x-auth");
        let oom = unsafe {
            emit_directives(
                std::ptr::null_mut(),
                Some(null_alloc),
                small.non_bypass_directives(),
                &mut out_hdrs,
                &mut out_cnt,
            )
        };
        assert!(oom.is_err());
        assert_eq!(out_cnt, 0);
    }
}
