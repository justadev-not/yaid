#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

use core::panic::PanicInfo;
use yaid::{
    boot,
    config::{self, Config},
    emergency, event,
    logging::Logger,
    service::Manager,
};
use yaid_common::{storage::StaticStorage, syscall};

yaid_common::freestanding_memory!();
yaid_common::linux_entry!(yaid_main);

// Initialized in place, not via a large stack temporary. Only yaid_main
// obtains a mutable reference, once, before the event loop begins.
static CONFIG: StaticStorage<Config> = StaticStorage::new(Config::new());
static STAGING: StaticStorage<Config> = StaticStorage::new(Config::new());

extern "C" fn yaid_main() -> ! {
    if syscall::getpid() != 1 {
        let _ = syscall::write(2, b"yaid: must run as PID 1 (use a disposable VM)\n");
        syscall::exit(1);
    }
    let mut log = Logger::early();
    log.banner();
    let mask = match event::prepare() {
        Ok(mask) => mask,
        Err(error) => {
            log.error(format_args!("Signal initialization: {error}"));
            log.finish(false);
            emergency::enter(b"yaid: emergency: signal setup failed\n");
        }
    };
    let boot = boot::initialize(&mut log);
    emergency::configure();
    if !boot.standard_ready {
        log.finish(false);
        emergency::enter(b"yaid: emergency: standard descriptors unavailable\n");
    }
    if boot.degraded {
        log.warn(format_args!(
            "Essential initialization degraded; continuing where possible"
        ));
    }
    if cfg!(feature = "panic-probe") {
        panic!("deliberate panic probe");
    }
    let config = CONFIG.try_claim().expect("configuration already claimed");
    let loaded = if let Err(error) = config::load(config, &log) {
        log.error(format_args!("Loading configuration: {error}"));
        log.finish(false);
        config.reset();
        false
    } else {
        true
    };
    if let Some(readonly) = config.root_remount.readonly() {
        match syscall::remount_root(readonly) {
            Ok(()) => log.info(format_args!(
                "Remounting root {}",
                if readonly { "read-only" } else { "read-write" }
            )),
            Err(e) => log.warn(format_args!("Remounting root: {e}")),
        }
    }
    if !config.text(config.hostname).is_empty() {
        match syscall::set_hostname(config.text(config.hostname)) {
            Ok(()) => log.info(format_args!("Setting hostname")),
            Err(e) => log.warn(format_args!("Setting hostname: {e}")),
        }
    }
    let root = config
        .find(config.text(config.target))
        .filter(|&id| config.services[id].kind == config::Kind::Target);
    if loaded && root.is_none() {
        log.error(format_args!(
            "Boot target {} unavailable",
            config.text(config.target)
        ));
        log.finish(false);
    }
    let loop_ = match event::EventLoop::new(mask) {
        Ok(l) => l,
        Err(e) => {
            log.error(format_args!("Event loop setup: {e}"));
            log.finish(false);
            emergency::enter(b"yaid: emergency: event loop unavailable\n");
        }
    };
    log.info(format_args!("Resolving dependencies"));
    // SAFETY: one manager for the lifetime of this PID 1 process.
    let staging = STAGING.try_claim().expect("staging already claimed");
    let manager = unsafe { Manager::boot(config, staging, root, &log) };
    if let Err(error) = loop_.run(&log, manager) {
        log.error(format_args!("Event loop failed: {error}"));
    }
    log.finish(false);
    emergency::enter(b"yaid: emergency: event loop unavailable\n");
}

#[panic_handler]
fn panic(_info: &PanicInfo<'_>) -> ! {
    if syscall::getpid() != 1 {
        syscall::exit(101);
    }
    emergency::panic_enter(b"\nyaid: panic: minimal emergency reaper\n");
}
