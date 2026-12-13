#!/usr/bin/env python3
"""Package tracked source at HEAD, audited production binaries and VM tests."""
import argparse
import gzip
import hashlib
import json
from pathlib import Path
import subprocess
import tarfile
import tomllib
from io import BytesIO

ROOT = Path(__file__).resolve().parents[1]
PRODUCTION = ('yaid', 'yaau', 'yaesh')
TEST = ('yaid-fixture', 'yaid-minimal', 'yaid-panic-probe', 'yaid-boot-probe')
FEATURES = ['cgroups', 'log-history', 'emergency-shell']


def git(root, *args):
    return subprocess.check_output(['git', *args], cwd=root)


def source_entries(root, prefix):
    """Use Git objects, not the worktree, so untracked files cannot leak in."""
    if Path(git(root, 'rev-parse', '--show-toplevel').decode().strip()) != root.resolve():
        raise ValueError('run from a Git source checkout')
    commit = git(root, 'rev-parse', 'HEAD').decode().strip()
    tree = git(root, 'rev-parse', commit+'^{tree}').decode().strip()
    if subprocess.run(['git', 'diff', '--quiet', commit, '--'], cwd=root).returncode:
        raise ValueError('tracked files differ from HEAD')
    entries = []
    for record in git(root, 'ls-tree', '-rz', '--full-tree', commit).split(b'\0'):
        if not record:
            continue
        header, name = record.split(b'\t', 1)
        mode, kind, oid = header.split()
        if kind != b'blob' or mode not in (b'100644', b'100755'):
            raise ValueError(f'unsupported tracked entry: {name!r}')
        entries.append((f'{prefix}/{name.decode()}', int(mode, 8) & 0o777,
                        git(root, 'cat-file', 'blob', oid.decode())))
    return commit, tree, entries


def staged_entries(builds, commit, tree):
    production, test = [], []
    for target in sorted(builds.iterdir()):
        if not target.is_dir() or target.name.startswith('.'):
            continue
        if target.is_symlink():
            raise ValueError(f'symlinked target directory: {target}')
        manifest = target/'build-info.json'
        if not manifest.is_file() or manifest.is_symlink():
            raise ValueError(f'missing build metadata: {manifest}')
        raw = manifest.read_bytes()
        info = json.loads(raw)
        if (info.get('source_commit') != commit or info.get('source_tree') != tree
                or info.get('tracked_clean') is not True or info.get('target') != target.name
                or info.get('production_features') != FEATURES):
            raise ValueError(f'build does not match the clean source revision: {target}')
        for name in PRODUCTION + TEST:
            path = target/name
            if not path.is_file() or path.is_symlink():
                raise ValueError(f'missing staged executable: {path}')
            data = path.read_bytes()
            if hashlib.sha256(data).hexdigest() != info.get('sha256', {}).get(name):
                raise ValueError(f'build digest mismatch: {path}')
            entry = (f'yaid-builds/{target.name}/{name}', 0o755, data)
            (production if name in PRODUCTION else test).append(entry)
        production.append((f'yaid-builds/{target.name}/build-info.json', 0o644, raw))
    if not production:
        raise ValueError('no staged executables')
    return production, test


def archive(path, entries, epoch):
    with path.open('wb') as raw, gzip.GzipFile(filename='', mode='wb', fileobj=raw, mtime=epoch) as compressed, tarfile.open(fileobj=compressed, mode='w') as tar:
        for name, mode, data in sorted(entries):
            info = tarfile.TarInfo(name)
            info.uid = info.gid = 0
            info.uname = info.gname = 'root'
            info.mtime = epoch
            info.mode = mode
            info.size = len(data)
            tar.addfile(info, BytesIO(data))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--builds', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--epoch', type=int, default=0, help='archive timestamp (default 0)')
    args = parser.parse_args()
    if not 0 <= args.epoch <= 2**32-1:
        parser.error('epoch must fit an unsigned 32-bit gzip timestamp')
    version = tomllib.loads((ROOT/'Cargo.toml').read_text())['workspace']['package']['version']
    release = 'yaid-' + version
    try:
        commit, tree, source = source_entries(ROOT, release)
        production, test = staged_entries(args.builds, commit, tree)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    args.output.mkdir(parents=True, exist_ok=True)
    manifests = []
    for suffix, entries in [('source', source), ('binaries', production), ('test-bundle', source+production+test)]:
        path = args.output/f'{release}-{suffix}.tar.gz'
        archive(path, entries, args.epoch)
        manifests.append(f'{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n')
        print(path)
    (args.output/f'{release}-SHA256SUMS').write_text(''.join(manifests))


if __name__ == '__main__':
    main()
