#!/usr/bin/env python3
"""Disposable Linux guest acceptance runner. No host mounts or privileged work.

Uses a caller-supplied kernel and the released static binaries; QMP verifies
actual guest shutdown/reset events. Never attaches a caller's existing disk.
"""
import argparse
import collections
import json
import math
import os
from pathlib import Path
import re
import selectors
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
PROMPT = rb'yaesh:[^\r\n]*# '
ARCH = {
    'x86_64': ('qemu-system-x86_64', 'q35', 'max', 'ttyS0', 'virtio-blk-pci'),
    'aarch64': ('qemu-system-aarch64', 'virt', 'cortex-a57', 'ttyAMA0', 'virtio-blk-device'),
    'riscv64': ('qemu-system-riscv64', 'virt', 'rv64', 'ttyS0', 'virtio-blk-device'),
}

class Failure(Exception):
    pass

class Skip(Exception):
    """An independently checked missing prerequisite, not a product failure."""
    pass

class Guest:
    def __init__(self, args, image, log, qmp_path, disk=None):
        exe, machine, cpu, console, block = ARCH[args.arch]
        if args.accel == 'kvm':
            cpu = 'host'
        self.log = log.open('wb')
        cmd = [args.qemu or exe, '-machine', machine, '-accel', args.accel,
               '-cpu', cpu, '-smp', str(args.cpus), '-m', str(args.memory),
               '-display', 'none', '-monitor', 'none', '-serial', 'stdio',
               '-nic', 'none', '-no-shutdown', '-kernel', str(args.kernel),
               '-initrd', str(image), '-append', f'console={console} rdinit=/init quiet loglevel=3 yaid.emergency_shell=1 {args.append}',
               '-qmp', f'unix:{qmp_path},server=on,wait=off']
        if disk is not None:
            cmd += ['-drive', f'file={disk},format=raw,if=none,id=data', '-device', f'{block},drive=data']
        self.started = time.monotonic()
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT, bufsize=0)
        self.sel = selectors.DefaultSelector()
        self.sel.register(self.proc.stdout, selectors.EVENT_READ, 'serial')
        self.serial = bytearray()
        self.events = []
        self.replies = []
        self.qbuf = bytearray()
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.qmp_log = log.with_suffix('.qmp.jsonl').open('w', encoding='utf-8')
        try:
            deadline = time.monotonic() + min(args.timeout, 10)
            while True:
                try:
                    self.sock.connect(str(qmp_path)); break
                except (FileNotFoundError, ConnectionRefusedError):
                    if self.proc.poll() is not None or time.monotonic() >= deadline:
                        raise Failure('QMP socket unavailable')
                    time.sleep(.025)
            self.sock.setblocking(False)
            self.sel.register(self.sock, selectors.EVENT_READ, 'qmp')
            self.wait(lambda: any('QMP' in x for x in self.replies), 5, 'QMP greeting')
            self.qmp('qmp_capabilities', 'capabilities')
            self.wait(lambda: any(x.get('id') == 'capabilities' and 'return' in x for x in self.replies), 5, 'QMP capabilities')
        except BaseException:
            self.close(); raise

    def qmp(self, command, ident):
        self.sock.sendall(json.dumps({'execute': command, 'id': ident}).encode() + b'\n')

    def pump(self, timeout):
        for key, _ in self.sel.select(max(0, timeout)):
            if key.data == 'serial':
                chunk = os.read(key.fileobj.fileno(), 65536)
                if not chunk:
                    self.sel.unregister(key.fileobj); continue
                self.log.write(chunk); self.log.flush()
                self.serial.extend(chunk)
                if len(self.serial) > 16 * 1024 * 1024:
                    raise Failure('serial output limit reached')
            else:
                try: chunk = self.sock.recv(65536)
                except BlockingIOError: continue
                if not chunk:
                    self.sel.unregister(self.sock); continue
                self.qbuf.extend(chunk)
                if len(self.qbuf) > 1024 * 1024:
                    raise Failure('QMP message limit reached')
                while b'\n' in self.qbuf:
                    line, _, rest = self.qbuf.partition(b'\n'); self.qbuf[:] = rest
                    if not line.strip(): continue
                    item = json.loads(line)
                    self.qmp_log.write(json.dumps(item) + '\n'); self.qmp_log.flush()
                    (self.events if 'event' in item else self.replies).append(item)

    def wait(self, pred, timeout, description):
        end = time.monotonic() + timeout
        while True:
            result = pred()
            if result: return result
            if self.proc.poll() is not None:
                self.pump(0)
                result = pred()
                if result: return result
                raise Failure(f'QEMU exited ({self.proc.returncode}) waiting for {description}')
            remaining = end - time.monotonic()
            if remaining <= 0: raise Failure(f'timed out: {description}')
            self.pump(min(.1, remaining))

    def expect(self, pattern, timeout=15, offset=0):
        pattern = re.compile(pattern, re.M)
        return self.wait(lambda: pattern.search(self.serial, offset), timeout, repr(pattern.pattern))

    def boot_summary(self, timeout, offset=0, allowed=('clean',)):
        match = self.expect(rb'System ready in (\d+)ms(?: \(with (warnings|errors)\))?\.', timeout, offset)
        severity = (match.group(2) or b'clean').decode()
        check(severity in allowed, f'unexpected boot outcome: {severity}; expected {allowed}')
        self.boot_severity = severity
        return match

    def boot(self, timeout, offset=0, allowed=('clean',)):
        return int(self.boot_summary(timeout, offset, allowed).group(1))

    def boot_console(self, timeout, offset=0):
        """Synchronize on the new boot summary, banner and prompt in that order."""
        summary = self.boot_summary(timeout, offset)
        banner = self.expect(rb'Yet Another Emergency Shell', timeout, summary.end())
        self.expect(PROMPT, timeout, banner.end())
        return int(summary.group(1))

    def send(self, command):
        self.proc.stdin.write(command.encode() + b'\n'); self.proc.stdin.flush()

    def command(self, command, timeout=10):
        offset = len(self.serial)
        self.send(command)
        end = self.expect(PROMPT, timeout, offset).end()
        return bytes(self.serial[offset:end])

    def status(self, name, wanted=None, timeout=10):
        end = time.monotonic() + timeout
        while True:
            response = self.command('status ' + name, timeout=max(.1, end-time.monotonic()))
            match = re.search(rb'^' + re.escape(name.encode()) + rb' (\w+)(?: pid=(\d+))?\r?$', response, re.M)
            if match and (wanted is None or match.group(1).decode() in wanted):
                return match.group(1).decode(), int(match.group(2)) if match.group(2) else None
            if time.monotonic() >= end: raise Failure(f'{name}: wanted {wanted}, got {response!r}')
            self.pump(.05)

    def accepted(self, command):
        check(b'Accepted' in self.command(command), command + ' not accepted')

    def power(self, command, timeout):
        # Do not require a prompt after power; the console may exit first.
        start = time.monotonic()
        offset = len(self.events)
        self.send(command)
        if command == 'reboot':
            event = 'RESET'; reason = 'guest-reset'
        else:
            event = 'SHUTDOWN'; reason = 'guest-shutdown'
        def seen():
            return next((e for e in self.events[offset:] if e.get('event') == event
                         and e.get('data', {}).get('guest') is True
                         and e.get('data', {}).get('reason') == reason), None)
        self.wait(seen, timeout, f'guest {event} ({reason})')
        return round((time.monotonic() - start) * 1000, 1)

    def close(self):
        if self.proc.poll() is None:
            try: self.qmp('quit', 'quit')
            except OSError: pass
            try: self.proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                self.proc.terminate()
                try: self.proc.wait(timeout=2)
                except subprocess.TimeoutExpired: self.proc.kill(); self.proc.wait()
        try: self.pump(0)
        except (OSError, Failure, ValueError): pass
        self.sel.close(); self.sock.close(); self.log.close(); self.qmp_log.close()
        self.proc.stdin.close(); self.proc.stdout.close()


def check(condition, message):
    if not condition: raise Failure(message)


def filesystem_registered(data, name):
    return any(line.strip() == name for line in data.splitlines())

def profile_for(case):
    return {'core': 'core', 'reload': 'core', 'cgroups': 'core', 'persistent': 'admin',
            'panic': 'empty', 'minimal': 'happy', 'recovery': 'invalid', 'bench': 'admin'}.get(case, case)


def run_case(args, case, run, work):
    result = {'case': case, 'run': run, 'arch': args.arch, 'result': 'FAIL'}
    log = args.output / f'{case}-{run:03d}.serial.log'
    result['serial_log'] = str(log)
    prof = profile_for(case)
    binary = args.binaries / {'panic': 'yaid-panic-probe', 'minimal': 'yaid-minimal'}.get(case, 'yaid')
    if not binary.is_file(): raise Failure(f'missing {binary}')
    image = work / f'{case}-{run}.cpio.gz'
    cmd = [sys.executable, str(ROOT / 'scripts/mkinitramfs.py'), str(binary), str(image), '--arch', args.arch,
           '--profile', prof, '--fixture', str(args.binaries/'yaid-fixture'), '--yaau', str(args.binaries/'yaau'), '--yaesh', str(args.binaries/'yaesh')]
    if case == 'minimal': cmd += ['--no-cgroups']
    if case not in ('panic', 'recovery', 'fatal', 'invalid'): cmd += ['--test-console']
    subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)
    disk = None
    if case == 'persistent':
        if not shutil.which('mkfs.ext4'): raise Skip('host mkfs.ext4 is not installed')
        disk = work / 'data.raw'
        with disk.open('wb') as f: f.truncate(64 * 1024 * 1024)
        subprocess.run(['mkfs.ext4', '-q', '-F', str(disk)], check=True)
    guest = Guest(args, image, log, work/'qmp.sock', disk)
    try:
        if case in ('recovery', 'panic', 'fatal', 'invalid'):
            guest.expect(rb'How Did We Get Here\?', args.timeout)
            guest.expect(PROMPT, args.timeout)
            check(b'Yet Another Unknown Command.' in guest.command('bad'), 'yaesh easter egg')
            if case == 'recovery':
                check(b'Configuration rejected' in guest.command('exec /sbin/yaau check'), 'invalid configuration not rejected')
                guest.command('write /etc/yaid/yaid.conf "[yaid]\\ndefault_target=default.target"')
                guest.send('reload')
                result['boot_ms'] = guest.boot(args.timeout)
                # Normal recovery shell is deliberately terminated after repair.
                guest.expect(rb'System ready in', args.timeout)
                # The repaired default target has no console; use a boot fixture
                # instead for QMP power checks. Do not claim shutdown here.
            else:
                result['poweroff_ms'] = guest.power('poweroff', args.timeout)
        else:
            allowed = {'warning': ('warnings',), 'failures': ('errors',),
                       'containment': ('errors',), 'readiness': ('errors',),
                       'core': ('errors',), 'reload': ('errors',), 'cgroups': ('errors',),
                       'startup-only': ('clean', 'errors')}.get(case, ('clean',))
            result['boot_ms'] = guest.boot(args.timeout, allowed=allowed)
            result['boot_severity'] = guest.boot_severity
            prompt = guest.expect(PROMPT, args.timeout)
            summary = re.search(rb'System ready in \d+ms[^\r\n]*', guest.serial)
            banner = guest.serial.find(b'Yet Another Emergency Shell')
            check(summary is not None and banner >= summary.end() and prompt.start() > banner,
                  'interactive console appeared before boot summary')
            result['prompt_after_launch_ms'] = round((time.monotonic() - guest.started) * 1000, 1)
            if case == 'empty':
                check(b'Configuration valid.' in guest.command('exec /sbin/yaau check'), 'offline configuration check')
            elif case in ('happy', 'minimal'):
                for name in ('setup','notify','fork','foreground','credentials'):
                    guest.status(name+'.service', {'Active'})
                guest.status('unused.service', {'Inactive'})
            elif case == 'warning':
                check(b'optional dependency' in guest.serial, 'missing optional warning')
            elif case == 'failures':
                for name in ('missing-exec','timeout','cycle-a','cycle-b','blocked','bad-fork'):
                    guest.status(name+'.service', {'Failed'})
                guest.status('healthy.service', {'Active'})
                guest.status('crash.service', {'Failed'}, 15)
            elif case == 'startup-only':
                guest.status('temporary.service', {'Failed'})
                guest.status('dependent.service', {'Active'})
            elif case in ('admin','bench','persistent'):
                for name in ('managed','tree','detached','admin-read','admin-denied'):
                    guest.status(name+'.service', {'Active'})
            elif case == 'containment':
                for name in ('managed','uncontained','warning','admin-read','admin-denied'):
                    guest.status(name+'.service', {'Active'})
                guest.status('diagnostic.service', {'Failed'})
                check(b'fixture: private stderr marker' in guest.command('logs'), 'missing root diagnostic log')
            elif case in ('readiness','core','reload','cgroups'):
                for name in ('pipe','pipe17','accepted','oneshot-tree','admin-read','admin-denied'):
                    guest.status(name+'.service', {'Active'})
                guest.status('broken-pipe.service', {'Failed'})
                check(b'readiness pipe closed before newline' in guest.command('status broken-pipe.service'), 'missing specific readiness EOF diagnosis')
                if case != 'readiness':
                    for name in ('pipe1023','malformed','ipc-root','orphan-check'):
                        guest.status(name+'.service', {'Active'})
            if case == 'core':
                guest.accepted('start slow.service')
                guest.status('slow.service', {'Starting'})
                guest.accepted('start wants-slow.service')
                guest.status('wants-slow.service', {'Queued'})
                response = guest.command('exec /sbin/yaau start independent.service --wait 5000')
                check(b'Desired state reached' in response, 'bounded start wait failed')
                guest.status('independent.service', {'Active'})
                response = guest.command('exec /sbin/yaau status independent.service --json')
                row = next((line for line in response.splitlines() if line.startswith(b'{')), b'null')
                status = json.loads(row)
                check(isinstance(status, dict) and status['state'] == 'Active' and
                      status['name'] == 'independent.service', 'JSON status mismatch')
                response = guest.command('exec /sbin/yaau list --json')
                row = next((line for line in response.splitlines() if line.startswith(b'[{')), b'null')
                listing = json.loads(row)
                check(isinstance(listing, list) and any(s['name'] == 'independent.service' for s in listing),
                      'JSON listing mismatch')
                guest.accepted('stop slow.service')
                guest.status('slow.service', {'Inactive'})
                guest.status('wants-slow.service', {'Active'})
                guest.accepted('start flap.service')
                guest.status('flap.service', {'Active'})
                guest.status('flap.service', {'Starting'})
                guest.accepted('start wants-flap.service')
                guest.status('wants-flap.service', {'Queued'})
                guest.command('write /run/yaid-flap-ready ready')
                guest.status('flap.service', {'Active'})
                guest.status('wants-flap.service', {'Active'})
                _, old = guest.status('managed.service', {'Active'})
                t = time.monotonic(); guest.accepted('restart managed.service')
                _, new = guest.status('managed.service', {'Active'})
                check(old != new, 'restart did not replace PID')
                result['restart_ms'] = round((time.monotonic()-t)*1000,1)
            if case == 'reload':
                _, before = guest.status('managed.service', {'Active'})
                # Insert definition sorted before existing services; stable live PID.
                guest.command('write /etc/yaid/services/aaa.service "[service]\\ntype=oneshot\\nexec=/bin/yaid-fixture\\narg=oneshot"')
                guest.accepted('reload')
                guest.status('aaa.service', {'Inactive'})
                check(guest.status('managed.service', {'Active'})[1] == before, 'live PID changed after reload')
                guest.accepted('start aaa.service'); guest.status('aaa.service', {'Active'})
                guest.command('write /etc/yaid/services/bad.service "[service]\\nnot-a-directive=yes"')
                check(b'Configuration rejected' in guest.command('exec /sbin/yaau check'), 'bad definition accepted by check')
                guest.accepted('reload')
                # Wait until asynchronous reload reports rejection in public logs.
                end = time.monotonic()+10
                while b'Reload rejected' not in guest.command('logs'):
                    if time.monotonic() > end: raise Failure('reload rejection not reported')
                    guest.pump(.1)
                check(guest.status('managed.service', {'Active'})[1] == before, 'rejected reload changed live PID')
            if case == 'cgroups':
                _, old = guest.status('managed.service', {'Active'})
                membership = guest.command(f'cat /proc/{old}/cgroup')
                match = re.search(rb'0::(/yaid/[^\r\n]+)', membership)
                check(match is not None, 'managed service has no owned cgroup')
                original = '/sys/fs/cgroup' + match.group(1).decode()
                # cgroup v2 does not support rename. Exercise the same-name
                # replacement hazard using actual migration and deletion.
                external = '/sys/fs/cgroup/yaid/external'
                moved = guest.command(f'exec /bin/yaid-fixture move-managed {old}')
                check(b'MOVED-MANAGED' in moved and b'yaesh: ' not in moved, 'fixture migration failed')
                check(b'0::/yaid/external' in guest.command(f'cat /proc/{old}/cgroup'), 'process migration not confirmed')
                check(b'populated 0' in guest.command(f'cat {original}/cgroup.events'), 'original not empty after migration')
                check(b'yaesh: ' not in guest.command(f'rmdir {original}'), 'original removal failed')
                check(b'ENOENT' in guest.command(f'cat {original}/cgroup.events'), 'original removal not confirmed')
                check(b'yaesh: ' not in guest.command(f'mkdir {original}'), 'replacement creation failed')
                check(b'populated 0' in guest.command(f'cat {original}/cgroup.events'), 'replacement not confirmed empty')
                guest.accepted('restart managed.service')
                _, new = guest.status('managed.service', {'Active'})
                check(old != new, 'replacement service not launched after actual deletion')
                check(b'ENOENT' in guest.command(f'cat /proc/{old}/cgroup'), 'old service process survived restart')
                check(b'populated 0' in guest.command(f'cat {original}/cgroup.events'), 'foreign replacement path removed')
                check(b'populated 0' in guest.command(f'cat {external}/cgroup.events'), 'external group removed or populated')
                new_membership = guest.command(f'cat /proc/{new}/cgroup')
                new_match = re.search(rb'^0::(/yaid/[^\r\n]+)', new_membership, re.M)
                check(new_match is not None and b'/sys/fs/cgroup'+new_match.group(1) != original.encode(), 'new process did not receive a distinct managed group')
                check(b'yaesh: ' not in guest.command(f'rmdir {original}'), 'replacement cleanup failed')
                check(b'yaesh: ' not in guest.command(f'rmdir {external}'), 'external cleanup failed')
                deep_root = '/sys/fs/cgroup' + new_match.group(1).decode()
                deep = deep_root
                for _ in range(48):
                    deep += '/d'
                    check(b'yaesh: ' not in guest.command(f'mkdir {deep}'), 'deep cgroup creation failed')
                guest.accepted('restart managed.service')
                _, newest = guest.status('managed.service', {'Active'}, 30)
                check(newest != new, 'deep cgroup retirement blocked restart')
                check(b'ENOENT' in guest.command(f'cat {deep_root}/cgroup.events'), 'deep cgroup survived retirement')
                guest.accepted('start nested.service'); guest.status('nested.service', {'Active'})
                guest.accepted('stop nested.service'); guest.status('nested.service', {'Inactive'})
                check(b'graceful' in guest.command('cat /run/yaid-nested-term'), 'nested process did not receive graceful TERM')
            if case == 'shutdown':
                guest.status('orphan.service', {'Active'})
                data = guest.command('cat /run/yaid-shutdown-orphan.pid')
                pid = re.search(rb'^([0-9]+)\r?$', data, re.M)
                check(pid is not None, 'shutdown orphan PID missing')
                check(b'yaesh: ' not in guest.command('cat /proc/' + pid.group(1).decode() + '/stat'), 'unmanaged orphan not alive')
            if case == 'persistent':
                filesystems = guest.command('cat /proc/filesystems')
                check(b'yaesh: ' not in filesystems, 'cannot inspect registered filesystems')
                if not filesystem_registered(filesystems, b'ext4'):
                    raise Skip('guest ext4 is not registered (need CONFIG_EXT4_FS=y)')
                end = time.monotonic() + 3
                while True:
                    block = guest.command('cat /sys/class/block/vda/dev')
                    if re.search(rb'^\d+:\d+\r?$', block, re.M): break
                    if b'ENOENT' not in block:
                        raise Failure('cannot inspect virtio disk: ' + repr(block))
                    if time.monotonic() >= end:
                        raise Skip('guest vda unavailable (need built-in virtio block and transport)')
                    guest.pump(.1)
                def mount_disk():
                    check(b'yaesh: ' not in guest.command('mkdir /mnt'), 'mkdir /mnt failed')
                    check(b'yaesh: ' not in guest.command('mount /dev/vda /mnt ext4'), 'mount failed with ext4 and vda present')
                    check(re.search(rb' /mnt [^\r\n]* - ext4 /dev/vda ', guest.command('cat /proc/self/mountinfo')) is not None,
                          'ext4 disk mount not confirmed')
                mount_disk()
                check(b'yaesh: ' not in guest.command('write /mnt/marker "persistent-data"'), 'write failed')
                check(b'persistent-data' in guest.command('cat /mnt/marker'), 'write not confirmed')
                offset = len(guest.serial)
                result['reboot_ms'] = guest.power('reboot', args.timeout)
                guest.expect(rb'Filesystem cleanup complete', 3, offset)
                result['second_boot_ms'] = guest.boot_console(args.timeout, offset)
                mount_disk()
                check(b'persistent-data' in guest.command('cat /mnt/marker'), 'persistent data lost')
            if case == 'bench':
                info = guest.command('cat /proc/1/status')
                rss = re.search(rb'VmRSS:\s+(\d+) kB', info)
                if rss: result['rss_kib'] = int(rss.group(1))
                def ticks():
                    data = guest.command('cat /proc/1/stat')
                    m = re.search(rb'^1 \([^\r\n]+\) ([A-Z]) ([^\r\n]+)', data, re.M)
                    if not m: raise Failure('cannot parse /proc/1/stat')
                    fields = m.group(2).split()  # index 0 is ppid, field 4
                    return int(fields[10]) + int(fields[11])
                a = ticks(); until = time.monotonic() + 1
                while time.monotonic() < until: guest.pump(until-time.monotonic())
                b = ticks()
                result['idle_cpu_ticks_approx_1s'] = b-a
                t=time.monotonic(); guest.status('managed.service', {'Active'})
                result['status_roundtrip_ms'] = round((time.monotonic()-t)*1000, 1)
            power_offset = len(guest.serial)
            result['poweroff_ms'] = guest.power('poweroff', args.timeout)
            if case in ('empty','bench','persistent','shutdown'):
                guest.expect(rb'Filesystem cleanup complete', 3, power_offset)
            if case == 'empty':
                guest.expect(rb'No remaining userspace processes', 3, power_offset)
            if case == 'shutdown':
                guest.expect(rb'Remaining process grace deadline reached; escalating', 3, power_offset)
                guest.expect(rb'No remaining userspace processes', 3, power_offset)
                check(result['poweroff_ms'] >= 1500, 'unmanaged TERM grace was cut short')
        result['result'] = 'PASS'
    finally:
        guest.close()
        qmp = work/'qmp.sock'
        if qmp.exists(): qmp.unlink()
    return result


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--kernel', required=True, type=Path)
    ap.add_argument('--binaries', required=True, type=Path)
    ap.add_argument('--arch', choices=ARCH, default='x86_64')
    ap.add_argument('--qemu', help='override emulator executable')
    ap.add_argument('--accel', choices=('tcg','kvm'), default='tcg')
    ap.add_argument('--cpus', type=int, default=2)
    ap.add_argument('--memory', type=int, default=512, help='guest MiB')
    ap.add_argument('--timeout', type=float, default=120)
    ap.add_argument('--append', default='', help='additional trusted guest kernel arguments')
    ap.add_argument('--output', type=Path, default=Path('vm-results'))
    ap.add_argument('--repeat', type=int, default=1)
    ap.add_argument('--require-all', action='store_true', help='fail the run if any prerequisites are missing')
    choices = ('empty','happy','warning','failures','startup-only','admin','containment','readiness','core','reload','cgroups','recovery','panic','minimal','persistent','bench','fatal','shutdown')
    ap.add_argument('--case', choices=choices, action='append', help='repeat option to choose scenarios')
    args = ap.parse_args()
    args.kernel = args.kernel.resolve(); args.binaries = args.binaries.resolve(); args.output = args.output.resolve()
    if not args.kernel.is_file(): ap.error('kernel does not exist')
    if not shutil.which(args.qemu or ARCH[args.arch][0]): ap.error('QEMU executable is not installed')
    if min(args.repeat,args.cpus,args.memory,args.timeout) <= 0: ap.error('positive repeat/cpus/memory/timeout required')
    for name in ('yaid', 'yaau', 'yaesh', 'yaid-fixture'):
        if not (args.binaries / name).is_file(): ap.error(f'missing {args.binaries / name}; extract the binaries archive')
    args.output.mkdir(parents=True, exist_ok=True)
    cases = args.case or ['empty','happy','warning','failures','startup-only','admin','containment','readiness','core','reload','cgroups','recovery','fatal','persistent','shutdown']
    if not args.case:
        for optional, name in [('panic','yaid-panic-probe'),('minimal','yaid-minimal')]:
            if (args.binaries/name).exists() or args.require_all: cases.append(optional)
    for case, name in [('panic','yaid-panic-probe'),('minimal','yaid-minimal')]:
        if case in cases and not (args.binaries/name).is_file(): ap.error(f'missing {args.binaries/name}')
    results = []
    with tempfile.TemporaryDirectory(prefix='yaid-vm-') as tmp:
        work=Path(tmp)
        for run in range(1,args.repeat+1):
            for case in cases:
                try: record = run_case(args,case,run,work)
                except Skip as e:
                    record={'case':case,'run':run,'arch':args.arch,'result':'SKIP','error':str(e),'serial_log':str(args.output/f'{case}-{run:03d}.serial.log')}
                except (Failure,OSError,ValueError,subprocess.CalledProcessError) as e:
                    record={'case':case,'run':run,'arch':args.arch,'result':'FAIL','error':str(e),'serial_log':str(args.output/f'{case}-{run:03d}.serial.log')}
                finally:
                    sock=work/'qmp.sock'
                    if sock.exists(): sock.unlink()
                results.append(record)
                print(f"{record['result']:4} {case} #{run}: {record.get('error',record.get('boot_ms',''))}", flush=True)
                (args.output/'results.json').write_text(json.dumps(results,indent=2)+'\n')
    summaries={}
    for case in cases:
        rows=[r for r in results if r['case']==case and r['result']=='PASS']
        summary={}
        for key in ('boot_ms','second_boot_ms','poweroff_ms','restart_ms','reboot_ms','rss_kib','status_roundtrip_ms','idle_cpu_ticks_approx_1s','prompt_after_launch_ms'):
            values=sorted(r[key] for r in rows if key in r)
            if values: summary[key]={'n':len(values),'min':values[0],'median':statistics.median(values),'p95':values[math.ceil(.95*len(values))-1],'max':values[-1]}
        summaries[case]=summary
    (args.output/'summary.json').write_text(json.dumps(summaries,indent=2)+'\n')
    failed=sum(r['result']=='FAIL' for r in results)
    skipped=sum(r['result']=='SKIP' for r in results)
    print(f'{len(results)-failed-skipped} passed, {failed} failed, {skipped} skipped. Logs: {args.output}')
    return int(bool(failed or (args.require_all and skipped)))

if __name__ == '__main__':
    sys.exit(main())
