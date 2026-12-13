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
        // Linux supplies argc, argv[], NULL, envp[], NULL, then auxv pairs.
        // Keep a pointer to auxv before entering Rust; the kernel's initial
        // stack remains live for the lifetime of the process.
        ".pushsection .bss.yaid_auxv,\"aw\",%nobits",
        ".p2align 3", ".Lyaid_auxv:", ".zero 8", ".popsection",
        ".pushsection .text._start,\"ax\",%progbits", ".global _start", ".type _start,%function", "_start:",
        "mov x0, sp",
        "ldr x9, [x0]", "add x9, x0, x9, lsl #3", "add x9, x9, #16",
        "2:", "ldr x10, [x9], #8", "cbnz x10, 2b",
        "adrp x10, .Lyaid_auxv", "str x9, [x10, :lo12:.Lyaid_auxv]",
        "mov x29, xzr", "mov x30, xzr", "bl {entry}", "brk #0", ".size _start, .-_start", ".popsection",
        // LLVM compiler-rt's AArch64 CPU detection references getauxval even
        // in static no_std binaries. Supply the lookup without libc or TLS.
        // Missing keys return zero; no errno is needed by compiler-rt.
        ".pushsection .text.getauxval,\"ax\",%progbits", ".global getauxval", ".type getauxval,%function", "getauxval:",
        "adrp x9, .Lyaid_auxv", "ldr x9, [x9, :lo12:.Lyaid_auxv]", "cbz x9, 4f",
        "3:", "ldp x10, x11, [x9], #16", "cbz x10, 4f", "cmp x10, x0", "b.ne 3b",
        "mov x0, x11", "ret",
        "4:", "mov x0, xzr", "ret",
        ".size getauxval, .-getauxval", ".popsection", entry = sym $entry,
    ); };
}
#[macro_export]
macro_rules! linux_entry {
    ($entry:path) => {
        $crate::linux_entry_args!($entry);
    };
}
