#!/usr/bin/env python3
"""One-command, unprivileged VM testing and reproducible guest kernel setup.

Fetches pinned upstream Linux sources only, verifies their SHA-256 digest,
compiles a guest kernel with all necessary drivers built in, and caches it.
Never installs packages, changes host init, mounts disks or runs downloaded code
with privileges. Released yaid binaries are read from the adjacent archive.
"""
import argparse
import datetime
import fcntl
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
# Pins from kernel.org's published v5.x/v6.x sha256sums.asc manifests.
# These are test kernels, not recommendations for production installations.
PINS = {
    '5.15': '57b2cf6991910e3b67a1b3490022e8a0674b6965c74c12da1e99d138d1991ee8',
    '5.15.223': 'c1faba89652ec4af585fb96131fdb70d99e891c2b368cbf6d9c1e5fb7f156c23',
    '6.12.85': 'e35ac999f40a6874493d8d60f33f1150d7a89ae5841c428da82257fbcd070aed',
}
ARCH = {
    'x86_64': ('x86', 'x86_64_defconfig', 'bzImage', 'arch/x86/boot/bzImage', 'x86_64-unknown-linux-gnu', 'x86_64-linux-gnu-'),
    'aarch64': ('arm64', 'defconfig', 'Image', 'arch/arm64/boot/Image', 'aarch64-unknown-linux-gnu', 'aarch64-linux-gnu-'),
    'riscv64': ('riscv', 'defconfig', 'Image', 'arch/riscv/boot/Image', 'riscv64gc-unknown-linux-gnu', 'riscv64-linux-gnu-'),
}
CASES = ('empty','happy','warning','failures','startup-only','admin','containment','readiness','core','reload','cgroups','recovery','panic','minimal','persistent','bench','fatal','shutdown')
COMMON = ('64BIT','SMP','BLOCK','BLK_DEV_INITRD','RD_GZIP','BINFMT_ELF',
          'MULTIUSER','PROC_FS','SYSFS','TMPFS','DEVTMPFS','NET','UNIX','CGROUPS','TTY','UNIX98_PTYS',
          'EPOLL','SIGNALFD','TIMERFD','EVENTFD','VIRTIO','VIRTIO_BLK','EXT4_FS')
TRANSPORT = {
    'x86_64': ('PCI','VIRTIO_PCI','SERIAL_8250','SERIAL_8250_CONSOLE'),
    'aarch64': ('VIRTIO_MMIO','SERIAL_AMBA_PL011','SERIAL_AMBA_PL011_CONSOLE'),
    'riscv64': ('VIRTIO_MMIO','SERIAL_8250','SERIAL_8250_CONSOLE','SERIAL_OF_PLATFORM'),
}
# In 5.15/6.12 defconfig these select the necessary buses. Some optional
# symbols are absent on one architecture; the required ones are verified.
EXTRA = ('VIRTIO_MENU','PCI','VIRTIO_PCI','VIRTIO_MMIO','DEVTMPFS_MOUNT',
         'CGROUP_PIDS','CGROUP_FREEZER','TMPFS_POSIX_ACL','IKCONFIG','IKCONFIG_PROC',
         'PRINTK','TTY','SERIAL_CORE','SERIAL_CORE_CONSOLE')
DISABLE = ('MODULES','MODULE_SIG','DEBUG_INFO','DEBUG_INFO_BTF','DEBUG_INFO_DWARF4',
           'DEBUG_INFO_DWARF5','WERROR','LOCALVERSION_AUTO',
           'WIRELESS','CFG80211','MAC80211','KEXEC_FILE','IMA','INTEGRITY',
           'SYSTEM_DATA_VERIFICATION','SYSTEM_TRUSTED_KEYRING',
           'SYSTEM_BLACKLIST_KEYRING','SYSTEM_REVOCATION_LIST')
RECIPE = 'kernel-config-3'


def host_arch():
    return {'amd64': 'x86_64', 'arm64': 'aarch64'}.get(platform.machine(), platform.machine())


def sha256(path):
    h = hashlib.sha256()
    with path.open('rb') as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b''):
            h.update(chunk)
    return h.hexdigest()


def require(programs):
    missing = [p for p in programs if not shutil.which(p)]
    if missing:
        raise RuntimeError('missing host tools: ' + ', '.join(missing) +
            '\nInstall the normal kernel-build/QEMU packages with your package manager. See docs/testing.md.\n'
            'No packages have been installed automatically.')


def run(cmd, **kw):
    print('+', ' '.join(map(str, cmd)), flush=True)
    subprocess.run(list(map(str, cmd)), check=True, **kw)


def download(version, cache, offline):
    filename = f'linux-{version}.tar.xz'
    path = cache / filename
    expected = PINS[version]
    if path.is_file() and sha256(path) == expected:
        return path
    if offline:
        raise RuntimeError(f'no verified cached archive for Linux {version}')
    url = f'https://cdn.kernel.org/pub/linux/kernel/v{version.split(".")[0]}.x/{filename}'
    print(f'Downloading {url} (roughly 120-140 MiB)', flush=True)
    fd, temp = tempfile.mkstemp(prefix=filename + '.', suffix='.part', dir=cache)
    temp = Path(temp)
    try:
        h = hashlib.sha256()
        size = 0
        with os.fdopen(fd, 'wb') as out, urllib.request.urlopen(url, timeout=60) as response:
            while True:
                chunk = response.read(1024 * 1024)
                if not chunk: break
                size += len(chunk)
                if size > 256 * 1024 * 1024:
                    raise RuntimeError('kernel download exceeds expected size limit')
                out.write(chunk)
                h.update(chunk)
        if h.hexdigest() != expected:
            raise RuntimeError(f'SHA-256 mismatch for {filename}; refusing to extract')
        temp.replace(path)
        print('SHA-256 verified:', expected, flush=True)
        return path
    finally:
        temp.unlink(missing_ok=True)


def prepare_kernel(version, arch, args):
    cache = args.cache
    cache.mkdir(parents=True, mode=0o700, exist_ok=True)
    karch, defconfig, target, relimage, _, cross_default = ARCH[arch]
    cross = args.cross_compile if args.cross_compile is not None else ('' if arch == host_arch() else cross_default)
    # The cache is private to the invoking user. A lock avoids concurrent
    # extraction/configuration and half-built image publication.
    lockfile = cache / '.lock'
    with lockfile.open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        recipe = hashlib.sha256(json.dumps([RECIPE, COMMON, EXTRA, TRANSPORT[arch], DISABLE, cross, args.cc]).encode()).hexdigest()[:16]
        dest = cache / 'build' / f'linux-{version}-{arch}-{recipe}'
        image = dest / relimage
        stamp = dest / 'yaid-kernel.json'
        cfg = dest / '.config'
        if image.is_file() and stamp.is_file() and cfg.is_file():
            try:
                record = json.loads(stamp.read_text())
                if (record.get('source_sha256') == PINS[version] and record.get('image_sha256') == sha256(image)
                    and record.get('config_sha256') == sha256(cfg)):
                    print('Using cached verified guest kernel:', image, flush=True)
                    return image
            except (ValueError, OSError):
                pass
        require(['make','gcc','flex','bison','bc','perl','openssl','tar','xz', args.cc or cross+'gcc', cross+'ld'])
        archive = download(version, cache, args.offline)
        source = cache / f'linux-{version}'
        if not (source / 'Makefile').is_file():
            if source.exists():
                raise RuntimeError(f'incomplete source directory {source}; remove it manually and retry')
            with tempfile.TemporaryDirectory(prefix='extract-', dir=cache) as tmp:
                # Digest verified above against the pinned upstream archive.
                run(['tar','-xJf',archive,'-C',tmp,'--no-same-owner','--no-same-permissions'])
                extracted = Path(tmp) / source.name
                if not (extracted / 'Makefile').is_file():
                    raise RuntimeError('unexpected upstream archive layout')
                extracted.rename(source)
        dest.mkdir(parents=True, exist_ok=True)
        stamp.unlink(missing_ok=True)
        make = ['make','-C',source,f'O={dest}',f'ARCH={karch}',f'CROSS_COMPILE={cross}']
        if args.cc: make.append('CC=' + args.cc)
        run(make + [defconfig])
        enable = dict.fromkeys(COMMON + EXTRA + TRANSPORT[arch])
        config = [source/'scripts/config','--file',cfg]
        for symbol in enable: config += ['--enable',symbol]
        for symbol in DISABLE: config += ['--disable',symbol]
        config += ['--enable','DEBUG_INFO_NONE','--set-str','SYSTEM_TRUSTED_KEYS','',
                   '--set-str','SYSTEM_REVOCATION_KEYS','','--set-str','LOCALVERSION','-yaid-test']
        run(config)
        run(make + ['olddefconfig'])
        values = set(cfg.read_text().splitlines())
        required = COMMON + TRANSPORT[arch]
        missing = [symbol for symbol in required if f'CONFIG_{symbol}=y' not in values]
        if missing or 'CONFIG_MODULES=y' in values:
            raise RuntimeError('guest configuration did not resolve required built-ins: ' + ', '.join(missing))
        # Kconfig select can override an explicit disable. Check the resolved
        # configuration before invoking legacy OpenSSL-dependent host tools.
        certificate_tools = ('SYSTEM_TRUSTED_KEYRING','SYSTEM_REVOCATION_LIST',
                             'MODULE_SIG_FORMAT')
        enabled = [symbol for symbol in certificate_tools if f'CONFIG_{symbol}=y' in values]
        if enabled:
            raise RuntimeError('guest configuration still enables certificate build tools: ' + ', '.join(enabled))
        run(make + [f'-j{args.jobs}',target])
        if not image.is_file() or image.stat().st_size == 0:
            raise RuntimeError('kernel build produced no boot image')
        stamp.write_text(json.dumps({'version':version,'architecture':arch,'source_sha256':PINS[version],
            'image_sha256':sha256(image),'config_sha256':sha256(cfg),'recipe':recipe}, indent=2)+'\n')
        print('Guest kernel ready:', image, flush=True)
        return image


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--arch', choices=(*ARCH,'all'), default=host_arch() if host_arch() in ARCH else 'x86_64')
    p.add_argument('--kernel-version', choices=(*PINS,'all'), default='5.15.223')
    p.add_argument('--kernel', type=Path, help='reuse a local guest kernel instead of fetching/building')
    p.add_argument('--binaries', type=Path, help='override release binary directory for one architecture')
    p.add_argument('--cache', type=Path, default=Path(os.environ.get('XDG_CACHE_HOME',Path.home()/'.cache'))/'yaid'/'test-kernels')
    p.add_argument('--output', type=Path, default=ROOT/('results-'+datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%SZ')))
    p.add_argument('--jobs', type=int, default=min(8,os.cpu_count() or 1))
    p.add_argument('--cross-compile', help='override cross compiler prefix for one architecture')
    p.add_argument('--cc', help='override kernel target C compiler (e.g. gcc-13)')
    p.add_argument('--accel', choices=('auto','kvm','tcg'), default='auto')
    p.add_argument('--cpus', type=int, default=2)
    p.add_argument('--memory', type=int, default=512)
    p.add_argument('--timeout', type=float, default=180)
    p.add_argument('--repeat', type=int, default=1)
    p.add_argument('--case', action='append', choices=CASES)
    p.add_argument('--offline', action='store_true', help='never fetch missing kernel sources')
    p.add_argument('--prepare-only', action='store_true', help='fetch/build kernel(s), skip VM execution')
    p.add_argument('--allow-skip', action='store_true', help='allow missing prerequisites even with prepared kernels')
    p.add_argument('--require-all', action='store_true', help='fail the run on skips, including local-kernel runs')
    args = p.parse_args()
    if os.geteuid() == 0: p.error('run as an ordinary user, not root or sudo')
    if args.arch == 'all' and args.accel == 'kvm': p.error('use auto or tcg for a multi-architecture matrix')
    if min(args.jobs,args.cpus,args.memory,args.timeout,args.repeat) <= 0: p.error('positive numeric options required')
    if args.arch == 'all' and (args.kernel or args.binaries or args.cross_compile is not None or args.cc):
        p.error('local kernel/binaries/compiler overrides require one architecture')
    if args.kernel and args.kernel_version == 'all': p.error('one local kernel cannot represent two versions')
    if args.require_all and args.allow_skip: p.error('choose require-all or allow-skip, not both')
    if args.kernel and not args.kernel.is_file(): p.error('local kernel file does not exist')
    args.cache = args.cache.expanduser().resolve()
    args.output = args.output.expanduser().resolve()
    arches = list(ARCH) if args.arch == 'all' else [args.arch]
    versions = ['5.15.223','6.12.85'] if args.kernel_version == 'all' else [args.kernel_version]
    strict = args.require_all or (not args.kernel and not args.allow_skip)
    # Check all required prebuilt executables and emulators before an expensive build.
    binaries = {}
    for arch in arches:
        binaries[arch] = (args.binaries or ROOT.parent/'yaid-builds'/ARCH[arch][4]).resolve()
        if not args.prepare_only:
            require(['qemu-system-'+arch])
            required = ['yaid','yaau','yaesh','yaid-fixture']
            if not args.case or 'panic' in args.case: required.append('yaid-panic-probe')
            if not args.case or 'minimal' in args.case: required.append('yaid-minimal')
            for name in required:
                if not (binaries[arch]/name).is_file():
                    raise RuntimeError(f'missing {binaries[arch]/name}; extract the release bundle')
            if strict and (not args.case or 'persistent' in args.case): require(['mkfs.ext4'])
    failed = False
    for arch in arches:
        for version in versions:
            kernel = args.kernel.resolve() if args.kernel else prepare_kernel(version,arch,args)
            if args.prepare_only:
                print(f'{arch}: {kernel}', flush=True)
                continue
            accel = args.accel
            if accel == 'auto':
                accel = 'kvm' if arch == host_arch() and os.access('/dev/kvm',os.R_OK|os.W_OK) else 'tcg'
            if accel == 'kvm' and arch != host_arch():
                raise RuntimeError('KVM cannot accelerate a different guest architecture')
            output = args.output / arch / ('local' if args.kernel else version)
            if (output/'results.json').exists():
                raise RuntimeError(f'results already exist in {output}; choose another --output')
            output.mkdir(parents=True,exist_ok=True)
            (output/'environment.json').write_text(json.dumps({'kernel':str(kernel),'kernel_sha256':sha256(kernel),
                'arch':arch,'accel':accel,'cpus':args.cpus,'memory_mib':args.memory,'repeat':args.repeat,
                'host':platform.uname()._asdict(),
                'qemu_version':subprocess.check_output(['qemu-system-'+arch,'--version'],text=True).splitlines()[0],
                'binaries':{name:sha256(binaries[arch]/name) for name in ('yaid','yaau','yaesh','yaid-fixture','yaid-minimal','yaid-panic-probe','yaid-boot-probe') if (binaries[arch]/name).is_file()}},indent=2)+'\n')
            command = [sys.executable,ROOT/'scripts/vm-test.py','--kernel',kernel,'--binaries',binaries[arch],
                       '--arch',arch,'--accel',accel,'--cpus',args.cpus,'--memory',args.memory,
                       '--timeout',args.timeout,'--repeat',args.repeat,'--output',output]
            if strict: command.append('--require-all')
            for case in args.case or []: command += ['--case',case]
            print('Running',arch,version if not args.kernel else str(kernel),'with',accel,flush=True)
            failed |= subprocess.run(list(map(str,command))).returncode != 0
    return int(failed)


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (RuntimeError, OSError, subprocess.CalledProcessError) as e:
        print('test setup:',e,file=sys.stderr)
        sys.exit(2)
