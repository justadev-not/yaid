//! Freestanding runtime symbols. Volatile byte accesses prevent LLVM from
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
            for i in 0..n {
                // SAFETY: the caller guarantees the destination range.
                unsafe {
                    dst.add(i).write_volatile(byte as u8);
                }
            }
            dst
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
