//! Freestanding runtime symbols. Volatile accesses prevent LLVM from
//! recognizing these loops as calls to the very routines being implemented.

// Expand only in a freestanding binary. Host tests use their normal runtime.
#[macro_export]
macro_rules! freestanding_memory {
    () => {
        /// # Safety
        /// The ranges must be valid for `n` bytes and must not overlap.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
            for i in 0..n {
                // SAFETY: range validity and non-overlap are the caller's contract.
                unsafe {
                    dst.add(i).write_volatile(src.add(i).read_volatile());
                }
            }
            dst
        }
        /// # Safety
        /// The ranges must be valid for `n` bytes; overlap is permitted.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
            if dst.addr() <= src.addr() {
                for i in 0..n {
                    // SAFETY: forward copying preserves overlapping source bytes here.
                    unsafe {
                        dst.add(i).write_volatile(src.add(i).read_volatile());
                    }
                }
            } else {
                for i in (0..n).rev() {
                    // SAFETY: backward copying preserves overlapping source bytes here.
                    unsafe {
                        dst.add(i).write_volatile(src.add(i).read_volatile());
                    }
                }
            }
            dst
        }
        /// # Safety
        /// `dst` must be writable for `n` bytes.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn memset(dst: *mut u8, byte: i32, n: usize) -> *mut u8 {
            // SAFETY: the caller guarantees the destination range.
            unsafe { $crate::runtime::fill_bytes(dst, byte as u8, n) }
        }
        /// # Safety
        /// Both input ranges must be readable for `n` bytes.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
            for i in 0..n {
                // SAFETY: the caller guarantees the input ranges.
                let (x, y) = unsafe { (a.add(i).read_volatile(), b.add(i).read_volatile()) };
                if x != y {
                    return i32::from(x) - i32::from(y);
                }
            }
            0
        }
        /// # Safety
        /// Both input ranges must be readable for `n` bytes.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn bcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
            // SAFETY: bcmp has the same range requirements as memcmp.
            unsafe { memcmp(a, b, n) }
        }
        /// # Safety
        /// `s` must point to a readable NUL-terminated byte string.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn strlen(s: *const u8) -> usize {
            let mut n = 0;
            // SAFETY: the caller guarantees a readable terminator.
            while unsafe { s.add(n).read_volatile() } != 0 {
                n += 1;
            }
            n
        }
    };
}

/// Initial argv from Linux process-entry stack. The kernel-created strings
/// live until exec or exit. No environment interpretation is performed.
/// # Safety
/// `stack` must be the original process-entry stack pointer, and the caller
/// must not mutate its argument strings while references exist.
pub unsafe fn arguments(stack: *const usize) -> Option<&'static [usize]> {
    let n = unsafe { *stack };
    if n > 128 {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts(stack.add(1), n) })
}
/// # Safety
/// `args` must be the immutable initial argv slice returned by arguments.
pub unsafe fn argument(args: &[usize], index: usize) -> Option<&'static core::ffi::CStr> {
    let p = *args.get(index)?;
    if p == 0 {
        return None;
    }
    Some(unsafe { core::ffi::CStr::from_ptr(p as *const _) })
}

/// Fill a valid byte range with aligned volatile word stores and byte tails.
/// # Safety
/// `dst` must be writable for `n` bytes; no access is made when `n == 0`.
pub unsafe fn fill_bytes(dst: *mut u8, byte: u8, n: usize) -> *mut u8 {
    const WORD: usize = core::mem::size_of::<usize>();
    let mut i = 0;
    // SAFETY: each access stays within the caller's range. Word stores occur
    // only after alignment and only when a complete word remains.
    unsafe {
        while i < n && !dst.add(i).cast::<usize>().is_aligned() {
            dst.add(i).write_volatile(byte);
            i += 1;
        }
        let word = usize::from_ne_bytes([byte; WORD]);
        while n - i >= WORD {
            dst.add(i).cast::<usize>().write_volatile(word);
            i += WORD;
        }
        while i < n {
            dst.add(i).write_volatile(byte);
            i += 1;
        }
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_respects_alignment_and_bounds() {
        for offset in 0..16 {
            for len in 0..65 {
                for byte in [0, 0x7f, 0xff] {
                    let mut actual = [0x55; 96];
                    let mut expected = actual;
                    expected[offset..offset + len].fill(byte);
                    // SAFETY: the tested ranges lie entirely within actual.
                    let dst = unsafe { actual.as_mut_ptr().add(offset) };
                    assert_eq!(unsafe { fill_bytes(dst, byte, len) }, dst);
                    assert_eq!(actual, expected);
                }
            }
        }
    }
}
