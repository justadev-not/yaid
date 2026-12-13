#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

pub mod abi;
mod arch;
pub mod fixed;
pub mod kernel_records;
pub mod storage;
pub mod syscall;

// The runtime supplies compiler-generated memory symbols only in deployed
// binaries, never in the host-side test harness.
pub mod runtime;

#[cfg(target_arch = "x86_64")]
pub const ARCH_NAME: &str = "X86_64";
#[cfg(target_arch = "aarch64")]
pub const ARCH_NAME: &str = "AARCH64";
#[cfg(target_arch = "riscv64")]
pub const ARCH_NAME: &str = "RISCV64";

pub mod protocol;

pub mod admin;
