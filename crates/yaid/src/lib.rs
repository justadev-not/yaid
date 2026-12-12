#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
pub mod boot;
pub mod config;
mod dependency;
pub mod emergency;
pub mod event;
pub mod limits;
pub mod logging;
#[cfg(feature = "boot-probe")]
mod probe;
mod process;
pub mod service;

#[cfg(feature = "cgroups")]
mod cgroup;
mod control;
mod shutdown;
