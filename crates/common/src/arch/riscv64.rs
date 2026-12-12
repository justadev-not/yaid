//! RV64 Linux syscall and process-entry ABI.
use core::arch::asm;
#[inline]
pub(crate) unsafe fn call(number: usize, args: [usize; 6]) -> isize {
    let mut result = args[0] as isize;
    // SAFETY: Linux uses a7 for the syscall number and a0..a5 for arguments.
    unsafe {
        asm!("ecall", in("a7") number, inlateout("a0") result,
        in("a1") args[1], in("a2") args[2], in("a3") args[3], in("a4") args[4], in("a5") args[5], options(nostack));
    }
    result
}
#[macro_export]
macro_rules! linux_entry_args {
    ($entry:path) => { core::arch::global_asm!(
        ".pushsection .text._start,\"ax\",@progbits", ".global _start", ".type _start,@function", "_start:",
        "mv a0, sp", "li s0, 0", "li ra, 0", "call {entry}", "ebreak", ".size _start, .-_start", ".popsection", entry = sym $entry,
    ); };
}
#[macro_export]
macro_rules! linux_entry {
    ($entry:path) => {
        $crate::linux_entry_args!($entry);
    };
}
