#!/usr/bin/env python3
"""Package the current source, production binaries and a separate test bundle."""
import argparse
import gzip
import hashlib
from pathlib import Path
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PRODUCTION = ('yaid', 'yaau', 'yaesh')
TEST = ('yaid-fixture', 'yaid-minimal', 'yaid-panic-probe', 'yaid-boot-probe')


def files(root):
    for path in sorted(root.rglob('*')):
        if path.is_file() and not path.is_symlink() and '__pycache__' not in path.parts and path.suffix != '.pyc':
            yield path


def archive(path, entries, epoch):
    with path.open('wb') as raw, gzip.GzipFile(filename='', mode='wb', fileobj=raw, mtime=epoch) as compressed, tarfile.open(fileobj=compressed, mode='w') as tar:
        for name, file in sorted(entries):
            info = tar.gettarinfo(str(file), arcname=name)
            info.uid = info.gid = 0
            info.uname = info.gname = 'root'
            info.mtime = epoch
            info.mode = 0o755 if file.stat().st_mode & 0o111 else 0o644
            with file.open('rb') as stream:
                tar.addfile(info, stream)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--builds', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--epoch', type=int, default=0, help='archive timestamp (default 0)')
    args = parser.parse_args()
    if args.epoch < 0 or args.epoch > 2**32-1:
        parser.error('epoch must fit an unsigned 32-bit gzip timestamp')
    version = tomllib.loads((ROOT/'Cargo.toml').read_text())['workspace']['package']['version']
    release = 'yaid-' + version
    source = [(f'{release}/{name}', ROOT/name) for name in ('README.md','CONTRIBUTING.md','LICENSE','Cargo.toml','Cargo.lock','.gitignore')]
    for directory in ('.cargo','config','crates','docs','integrations','scripts'):
        source.extend((f'{release}/{p.relative_to(ROOT)}', p) for p in files(ROOT/directory))
    production, test = [], []
    for target in sorted(args.builds.iterdir()):
        if not target.is_dir():
            continue
        for name in PRODUCTION + TEST:
            path = target/name
            if not path.is_file() or path.is_symlink():
                parser.error(f'missing staged executable: {path}')
            entry = (f'yaid-builds/{target.name}/{name}', path)
            (production if name in PRODUCTION else test).append(entry)
    if not production:
        parser.error('no staged executables')
    args.output.mkdir(parents=True, exist_ok=True)
    manifests = []
    for suffix, entries in [('source',source),('binaries',production),('test-bundle',source+production+test)]:
        path = args.output/f'{release}-{suffix}.tar.gz'
        archive(path, entries, args.epoch)
        manifests.append(f'{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n')
        print(path)
    (args.output/f'{release}-SHA256SUMS').write_text(''.join(manifests))


if __name__ == '__main__':
    main()
