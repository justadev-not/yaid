//! One-time ownership of statically allocated storage, without an allocator.
use core::{
    cell::UnsafeCell,
    sync::atomic::{AtomicBool, Ordering},
};

pub struct StaticStorage<T> {
    claimed: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: exactly one caller can obtain the exclusive reference; T must be
// transferable to whichever thread wins the claim. No other access is exposed.
unsafe impl<T: Send> Sync for StaticStorage<T> {}

impl<T> StaticStorage<T> {
    pub const fn new(value: T) -> Self {
        Self {
            claimed: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    /// Claim storage once for the lifetime of the process. It is never released.
    #[allow(clippy::mut_from_ref)]
    pub fn try_claim(&'static self) -> Option<&'static mut T> {
        if self.claimed.swap(true, Ordering::AcqRel) {
            return None;
        }
        // SAFETY: only the successful claimant can access the value, and the
        // claim cannot be reset. The static allocation outlives the reference.
        Some(unsafe { &mut *self.value.get() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_is_exclusive_and_permanent() {
        static STORAGE: StaticStorage<u32> = StaticStorage::new(7);
        let value = STORAGE.try_claim().unwrap();
        *value = 42;
        assert!(STORAGE.try_claim().is_none());
        assert_eq!(*value, 42);
    }
}
