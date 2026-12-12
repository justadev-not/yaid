//! AArch64 Linux syscall and process-entry ABI.
use core::arch::asm;
#[inline]
pub(crate) unsafe fn call(number: usize, args: [usize; 6]) -> isize {
    let mut result = args[0] as isize;
    // SAFETY: Linux uses x8 for the syscall number and x0..x5 for arguments.
    unsafe {
        asm!("svc #0", in("x8") number, inlateout("x0") result,
        in("x1") args[1], in("x2") args[2], in("x3") args[3], in("x4") args[4], in("x5") args[5], options(nostack));
    }
    result
}
#[macro_export]
macro_rules! linux_entry_args {
    ($entry:path) => { core::arch::global_asm!(
        ".pushsection .text._start,\"ax\",%progbits", ".global _start", ".type _start,%function", "_start:",
        "mov x0, sp", "mov x29, xzr", "mov x30, xzr", "bl {entry}", "brk #0", ".size _start, .-_start", ".popsection", entry = sym $entry,
    ); };
}
#[macro_export]
macro_rules! linux_entry {
    ($entry:path) => {
        $crate::linux_entry_args!($entry);
    };
}
