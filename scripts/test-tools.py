#!/usr/bin/env python3
"""Host-only regression tests for the test tooling, no VM/network needed."""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import subprocess
import shutil
import re
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent

def load(name):
    spec = importlib.util.spec_from_file_location(name, HERE/(name+'.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module

setup = load('test-release')
vm = load('vm-test')
image = load('mkinitramfs')
package = load('package-release')
bench = load('compare-bench')

class Tools(unittest.TestCase):
    def test_benchmark_comparison(self):
        with tempfile.TemporaryDirectory() as d:
            a, b = Path(d)/'before', Path(d)/'after'
            env = dict(kernel_sha256='kernel', arch='x86_64', accel='tcg', cpus=2,
                       memory_mib=512, host={'machine':'x86_64'}, qemu_version='test', repeat=3,
                       binaries={'yaid':'before'})
            for directory, value in ((a, 10), (b, 8)):
                directory.mkdir()
                (directory/'environment.json').write_text(json.dumps(env))
                rows = [dict(case='bench', run=i, result='PASS', arch='x86_64',
                             **{key: 0 if key.startswith('idle') else value+i for key in bench.METRICS})
                        for i in range(1, 4)]
                (directory/'results.json').write_text(json.dumps(rows))
                summary = {}
                for key in bench.METRICS:
                    values = [r[key] for r in rows]
                    summary[key] = dict(n=3, min=values[0], median=values[1], p95=values[2], max=values[2])
                (directory/'summary.json').write_text(json.dumps({'bench':summary}))
                env['binaries'] = {'yaid':'after'}
            result = bench.compare(a,b)
            self.assertEqual(result['metrics']['boot_ms']['median_delta'], -2)
            self.assertEqual(result['metrics']['boot_ms']['baseline']['p95'], 13)
            self.assertIsNone(result['metrics']['idle_cpu_ticks_approx_1s']['median_percent'])
            env['cpus'] = 4
            (b/'environment.json').write_text(json.dumps(env))
            with self.assertRaisesRegex(ValueError, 'different benchmark environments'):
                bench.compare(a,b)
            (b/'results.json').write_text(json.dumps(rows[:2]))
            with self.assertRaisesRegex(ValueError, 'incomplete benchmark run count'):
                bench.load_run(b)
            (b/'results.json').write_text(json.dumps(rows))
            (b/'summary.json').write_text(json.dumps({'bench':{}}))
            with self.assertRaisesRegex(ValueError, 'summary does not match'):
                bench.load_run(b)
            rows[0]['result'] = 'SKIP'
            (b/'results.json').write_text(json.dumps(rows))
            with self.assertRaisesRegex(ValueError, 'failed, skipped'):
                bench.load_run(b)

    def test_pins_and_architectures(self):
        for digest in setup.PINS.values():
            self.assertRegex(digest, r'^[0-9a-f]{64}$')
        self.assertEqual(set(setup.ARCH), set(vm.ARCH))
        self.assertEqual(set(setup.ARCH), set(setup.TRANSPORT))
        self.assertIn('EXT4_FS', setup.COMMON)
        self.assertIn('VIRTIO_BLK', setup.COMMON)
        self.assertIn('MODULES', setup.DISABLE)

    def test_offline_missing_and_bad_archive(self):
        with tempfile.TemporaryDirectory() as d:
            cache = Path(d)
            with patch.object(setup.urllib.request, 'urlopen', side_effect=AssertionError('unexpected network')):
                with self.assertRaises(RuntimeError): setup.download('5.15',cache,True)
                (cache/'linux-5.15.tar.xz').write_bytes(b'wrong')
                with self.assertRaises(RuntimeError): setup.download('5.15',cache,True)

    def test_verified_kernel_cache_reused_without_tools_or_network(self):
        with tempfile.TemporaryDirectory() as d:
            cache = Path(d)
            arch, version = 'x86_64', '5.15.223'
            args = argparse.Namespace(cache=cache,cross_compile='',cc=None,offline=True,jobs=1)
            recipe=hashlib.sha256(json.dumps([setup.RECIPE,setup.COMMON,setup.EXTRA,setup.TRANSPORT[arch],setup.DISABLE,'',None]).encode()).hexdigest()[:16]
            dest=cache/'build'/f'linux-{version}-{arch}-{recipe}'
            kernel=dest/setup.ARCH[arch][3]
            kernel.parent.mkdir(parents=True)
            kernel.write_bytes(b'cached-test-image')
            cfg=dest/'.config'; cfg.write_text('test\n')
            stamp=dest/'yaid-kernel.json'
            stamp.write_text(json.dumps({'source_sha256':setup.PINS[version],'image_sha256':setup.sha256(kernel),'config_sha256':setup.sha256(cfg)}))
            with patch.object(setup,'require',side_effect=AssertionError('unexpected build tool invocation')):
                self.assertEqual(setup.prepare_kernel(version,arch,args),kernel)
            # A corrupted image cannot be accepted from this cache.
            kernel.write_bytes(b'corrupted')
            with patch.object(setup,'require',side_effect=RuntimeError('cache rebuild required')):
                with self.assertRaisesRegex(RuntimeError,'rebuild required'):
                    setup.prepare_kernel(version,arch,args)

    def test_fixture_ipc_order_and_console_handover(self):
        for profile in ('admin','containment','readiness','core'):
            _, defs=image.definitions(profile)
            self.assertIn('after_boot = true',defs['console.service'])
            self.assertIn('wants = console.service',defs['default.target'])
            self.assertNotIn('requires = console.service',defs['default.target'])
        _, defs=image.definitions('core')
        for name in ('admin-read','admin-denied'):
            self.assertIn('requires = '+name+'.service',defs['ipc-hold.service'])
        self.assertIn('requires = ipc-hold.service',defs['ipc-root.service'])

    def test_persistent_prerequisite_classification(self):
        self.assertFalse(vm.filesystem_registered(b'nodev\tsysfs\nnodev\ttmpfs\n',b'ext4'))
        self.assertFalse(vm.filesystem_registered(b'nodev\text4\n',b'ext4'))
        self.assertTrue(vm.filesystem_registered(b'nodev\ttmpfs\r\n\text4\r\n',b'ext4'))

    def test_reboot_ignores_old_prompt(self):
        guest = object.__new__(vm.Guest)
        guest.serial = bytearray(b'yaesh:/# reboot\nAccepted\nyaesh:/#\nSystem ready in 7ms.\nYet Another Emergency Shell\nyaesh:/# ')
        offsets = []
        def expect(pattern, timeout=15, offset=0):
            import re
            match = re.compile(pattern, re.M).search(guest.serial, offset)
            self.assertIsNotNone(match)
            offsets.append(match.start())
            return match
        guest.expect = expect
        self.assertEqual(guest.boot_console(1, offset=0), 7)
        self.assertEqual(offsets[-1], guest.serial.rfind(b'yaesh:/# '))
        self.assertGreater(offsets[-1], offsets[0])

    def test_boot_summary_outcomes(self):
        guest = object.__new__(vm.Guest)
        guest.expect = lambda pattern, timeout, offset: re.search(pattern, guest.serial[offset:])
        for suffix, severity in ((b'', 'clean'), (b' (with warnings)', 'warnings'), (b' (with errors)', 'errors')):
            guest.serial = b'System ready in 12ms' + suffix + b'.'
            self.assertEqual(guest.boot(1, allowed=(severity,)), 12)
            self.assertEqual(guest.boot_severity, severity)
            if severity != 'clean':
                with self.assertRaises(vm.Failure):
                    guest.boot(1)

    def test_release_source_is_tracked_and_clean(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            def git(*args):
                subprocess.run(['git', *args], cwd=root, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            git('init', '-q'); git('config', 'user.name', 'Test'); git('config', 'user.email', 'test@example.invalid')
            (root/'tracked').write_bytes(b'original')
            git('add', 'tracked'); git('commit', '-qm', 'test')
            (root/'secret').write_bytes(b'untracked')
            commit, tree, entries = package.source_entries(root, 'release')
            self.assertEqual(entries, [('release/tracked', 0o644, b'original')])
            package.archive(root/'a.gz', entries, 0)
            package.archive(root/'b.gz', entries, 0)
            self.assertEqual((root/'a.gz').read_bytes(), (root/'b.gz').read_bytes())
            (root/'tracked').write_bytes(b'changed')
            with self.assertRaisesRegex(ValueError, 'differ from HEAD'):
                package.source_entries(root, 'release')
            build = root/'builds'/'target'; build.mkdir(parents=True)
            hashes = {}
            for name in package.PRODUCTION + package.TEST:
                (build/name).write_bytes(name.encode())
                hashes[name] = hashlib.sha256(name.encode()).hexdigest()
            (build/'build-info.json').write_text(json.dumps(dict(source_commit=commit, source_tree=tree, tracked_clean=True, target='target', production_features=package.FEATURES, sha256=hashes)))
            production, tests = package.staged_entries(root/'builds', commit, tree)
            self.assertEqual(len(production), 4)
            self.assertEqual(len(tests), 4)
            (build/'yaid').write_bytes(b'corrupted')
            with self.assertRaisesRegex(ValueError, 'digest mismatch'):
                package.staged_entries(root/'builds', commit, tree)

    @unittest.skipUnless(all(shutil.which(x) for x in ('cc', 'strip', 'readelf')), 'native ELF tools unavailable')
    def test_elf_audit_requires_symbols(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            source = root/'test.c'; exe = root/'test'
            source.write_text('void _start(void) { for (;;) {} }\n')
            subprocess.run(['cc', '-nostdlib', '-static', '-fno-pie', '-no-pie', '-Wl,-z,noexecstack', str(source), '-o', str(exe)], check=True)
            audit = ['sh', str(HERE/'audit-elf.sh'), str(exe)]
            self.assertEqual(subprocess.run(audit, capture_output=True).returncode, 0)
            subprocess.run(['strip', str(exe)], check=True)
            self.assertNotEqual(subprocess.run(audit, capture_output=True).returncode, 0)

    def test_build_rejects_probe_options(self):
        with tempfile.TemporaryDirectory() as d:
            result = subprocess.run(['sh', str(HERE/'build-release.sh'), 'x86_64-unknown-linux-gnu', d, '--features', 'panic-probe'], capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b'Unsupported extra Cargo option', result.stderr)

    def test_certificates_stay_disabled(self):
        for symbol in ('WIRELESS','CFG80211','SYSTEM_DATA_VERIFICATION','SYSTEM_TRUSTED_KEYRING','SYSTEM_REVOCATION_LIST'):
            self.assertIn(symbol, setup.DISABLE)

    def test_unmanaged_shutdown_fixture(self):
        _, defs=image.definitions('shutdown')
        self.assertIn('requires = orphan.service',defs['default.target'])
        self.assertIn('type = oneshot',defs['orphan.service'])
        self.assertIn('cgroup = false',defs['orphan.service'])
        self.assertIn('arg = shutdown-orphan',defs['orphan.service'])

if __name__ == '__main__':
    unittest.main(verbosity=2)
