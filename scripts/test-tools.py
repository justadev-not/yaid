#!/usr/bin/env python3
"""Host-only regression tests for the test tooling, no VM/network needed."""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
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

class Tools(unittest.TestCase):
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
