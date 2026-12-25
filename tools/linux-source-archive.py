"""Build or check RPM Source0 against this prepared workspace (Python 3.11+).

Run tools/prepare-rdp-deps.py --check first. No registry, Source1 (vendor),
Source2 (notices), QA fixtures or build directories are read from the archive.
"""
import argparse
import gzip
import hashlib
import io
from pathlib import Path
import re
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PREFIX = 'ptsr-src/'  # packaging/linux/ptsr.spec: %setup -n ptsr-src
# Independently reviewed artwork. Update the corresponding digest when replacing
# the 256x256 launcher or the 6x4 session atlas, not when rebuilding an archive.
ARTWORK = {
    # eframe includes this fallback at compile time, independently of the RPM launcher.
    '.cargo-vendor/eframe-0.35.0/data/icon.png':
        '9e076c34e32a0b0ef35c62ebf6be8b5594a4601e7bcd478b681e9eff1f327973',
    'crates/ptsr-desktop/assets/ptsr.png':
        '8b197acab5c94dcc1899a16495cf5fa95abdbb658d20ec5146a09da367bef1a7',
    'crates/ptsr-desktop/assets/session-icons.png':
        'fbc1260a0f3a32a0b64e2a86cd6ed36e0a2b0f41f00812581ce0581d664411b8',
}
REQUIRED = (
    'Cargo.toml', 'Cargo.lock', 'LICENSE', 'PREVIEW_BUILD', 'packaging/linux/ptsr.desktop',
    'crates/ptsr-app/build.rs', 'crates/ptsr-app/ptsr.rc',
    'crates/ptsr-app/src/main.rs', 'crates/ptsr-rdp/src/main.rs',
    'crates/ptsr-desktop/assets/ptsr.ico', *ARTWORK,
    'crates/ptsr-desktop/assets/fonts/Cantarell-VF.otf',
    'crates/ptsr-desktop/assets/fonts/LICENSE-OFL-1.1.txt',
    'crates/ptsr-desktop/assets/fonts/SOURCE.md',
)


def checked(path):
    # Reject directory links too, before reading a manifest or descending into src.
    if path.resolve(strict=True) != path or not path.is_relative_to(ROOT):
        raise ValueError(f'not a local source: {path}')
    return path


def sources(directory):
    for path in checked(directory).iterdir():
        if checked(path).is_dir():
            yield from sources(path)
        elif path.suffix == '.rs':
            yield path


def files():
    manifest = tomllib.loads(checked(ROOT / 'Cargo.toml').read_text(encoding='utf8'))
    selected = {ROOT / name for name in REQUIRED}
    for member in manifest['workspace']['members']:
        if not re.fullmatch(r'crates/ptsr-[a-z-]+', member):
            raise ValueError(f'unexpected workspace member: {member}')
        crate = checked(ROOT / member)
        selected.update((crate / 'Cargo.toml', crate / 'src/lib.rs'))
        selected.update(sources(crate / 'src'))

    for name, patch in manifest['patch']['crates-io'].items():
        path = patch.get('path', '')
        if not re.fullmatch(r'\.cargo-vendor/[a-zA-Z0-9_-]+-[0-9][a-zA-Z0-9.+_-]*', path):
            raise ValueError(f'unexpected patch path for {name}: {path}')
        crate = checked(ROOT / path)
        cargo = checked(crate / 'Cargo.toml')
        package = tomllib.loads(cargo.read_text(encoding='utf8'))
        if package['package']['name'] != name or package.get('lib', {}).get('path', 'src/lib.rs') != 'src/lib.rs':
            raise ValueError(f'unexpected library in {path}')
        selected.update((cargo, crate / 'src/lib.rs'))
        rust = sources(crate / 'src')
        if name == 'virtual-file-transfer':
            # Keep the prepared source intact; omit only this pinned cfg(test) module in Source0.
            stream = checked(crate / 'src/windows/stream.rs')
            if (path != '.cargo-vendor/virtual-file-transfer-0.1.0'
                    or package['package']['version'] != '0.1.0'
                    or '\n#[cfg(test)]\nmod tests;' not in stream.read_text(encoding='utf8')):
                raise ValueError('review stream test modules before packaging')
            tests = crate / 'src/windows/stream/tests'
            selected.update(src for src in rust if src.parent != tests)
        elif name == 'accesskit_windows':
            # Keep the upstream test module in the prepared crate, not in RPM Source0.
            if (path != '.cargo-vendor/accesskit_windows-0.32.1'
                    or package['package']['version'] != '0.32.1'
                    or '\n#[cfg(test)]\nmod tests;' not in (crate / 'src/lib.rs').read_text(encoding='utf8')):
                raise ValueError('review AccessKit test modules before packaging')
            tests = crate / 'src/tests'
            selected.update(src for src in rust if not src.is_relative_to(tests))
        else:
            selected.update(rust)
        for extra in ('build.rs', 'README.md', 'LICENSE-MIT', 'LICENSE-APACHE', 'PTSR-PATCH.md'):
            if (crate / extra).exists():
                selected.add(crate / extra)
        if name == 'eframe' and f'{path}/data/icon.png' not in ARTWORK:
            raise ValueError('review the eframe fallback icon before packaging')
    return sorted((checked(path) for path in selected), key=lambda p: p.relative_to(ROOT).as_posix())


def check_launcher(data):
    # The RPM installs /usr/bin/ptsr and hicolor/.../apps/ptsr.png. An
    # internally consistent archive can still point at an obsolete launcher.
    required = {'Type': 'Application', 'Exec': 'ptsr', 'Icon': 'ptsr', 'Terminal': 'false'}
    remaining = set(required)
    section = None
    seen = False
    for raw in data.decode('utf8').splitlines():
        line = raw.strip()
        if not line or line.startswith('#'):
            continue
        if line.startswith('['):
            section = line
            if section == '[Desktop Entry]':
                if seen:
                    raise ValueError('invalid desktop launcher: repeated Desktop Entry')
                seen = True
            continue
        if section != '[Desktop Entry]':
            continue
        key, sep, value = line.partition('=')
        key = key.strip()
        if key in required:
            if not sep or key not in remaining or required[key] != value.strip():
                raise ValueError(f'invalid desktop launcher: {key}')
            remaining.remove(key)
    if remaining:
        raise ValueError('invalid desktop launcher: missing ' + ', '.join(sorted(remaining)))


def check_cli_identity(entries):
    # ptsr-app prints ptsr-model's CARGO_PKG_VERSION, not its own.
    workspace = tomllib.loads(entries[PREFIX + 'Cargo.toml'].decode('utf8'))['workspace']
    version = workspace['package']['version']
    for name in ('ptsr-app', 'ptsr-model'):
        path = f'crates/{name}/Cargo.toml'
        package = tomllib.loads(entries[PREFIX + path].decode('utf8'))['package']
        declared = package.get('version')
        if package['name'] != name or declared not in (version, {'workspace': True}):
            raise ValueError(f'CLI version mismatch: {path}')
    label = entries[PREFIX + 'PREVIEW_BUILD'].decode('utf8').strip()
    if not label or len(label.splitlines()) != 1:
        raise ValueError('invalid PREVIEW_BUILD')


def contents():
    result = {}
    for path in files():
        if not path.is_file() or not path.stat().st_size:
            raise ValueError(f'missing or empty input: {path}')
        name = path.relative_to(ROOT).as_posix()
        data = path.read_bytes()
        if name == 'packaging/linux/ptsr.desktop':
            check_launcher(data)
        if name in ARTWORK and hashlib.sha256(data).hexdigest() != ARTWORK[name]:
            raise ValueError(f'unexpected artwork: {name}')
        result[PREFIX + name] = data
    check_cli_identity(result)
    return result


def create(output, expected):
    with output.open('xb') as raw, gzip.GzipFile(fileobj=raw, mode='wb', mtime=0, filename='') as gz:
        with tarfile.open(fileobj=gz, mode='w|') as archive:
            for name, data in expected.items():
                entry = tarfile.TarInfo(name)
                entry.size = len(data)
                entry.mode = 0o644
                archive.addfile(entry, io.BytesIO(data))


def verify(output, expected):
    # Compare with the checkout, never with a list supplied by the archive itself.
    missing = set(expected)
    # tarfile stops at the first end block. Read gzip to EOF to verify the
    # trailer too; bound expansion by the known files plus header/padding space.
    limit = sum(map(len, expected.values())) + 2048 * len(expected) + tarfile.RECORDSIZE
    with gzip.open(output, 'rb') as gz:
        raw = gz.read(limit + 1)
    if len(raw) > limit:
        raise ValueError('oversized Source0')
    with tarfile.open(fileobj=io.BytesIO(raw), mode='r:') as archive:
        for entry in archive:
            name = entry.name
            if name not in missing or entry.type != tarfile.REGTYPE or entry.mode != 0o644:
                raise ValueError(f'unexpected or duplicate entry: {name}')
            data = expected[name]
            if entry.size != len(data):
                raise ValueError(f'wrong size: {name}')
            reader = archive.extractfile(entry)
            if reader is None or reader.read() != data:
                raise ValueError(f'wrong content: {name}')
            missing.remove(name)
        trailer = raw[archive.offset:]
        if len(trailer) < 2 * tarfile.BLOCKSIZE or any(trailer):
            raise ValueError('incomplete or unexpected tar trailer')
    if missing:
        raise ValueError(f'missing entry: {min(missing)}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check', action='store_true', help='check an existing Source0 without extracting it')
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    try:
        expected = contents()
        if not args.check:
            create(args.output, expected)
        verify(args.output, expected)
        with args.output.open('rb') as raw:
            print(len(expected), 'source files', hashlib.file_digest(raw, 'sha256').hexdigest())
    except (OSError, ValueError, KeyError, tarfile.TarError, EOFError) as exc:
        parser.error(str(exc))


if __name__ == '__main__':
    main()
