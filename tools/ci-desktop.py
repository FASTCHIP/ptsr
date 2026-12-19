"""Shared desktop build checks. The source digest is NOT a Git revision."""
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import tomllib


def source_id(root):
    # Use the same byte selection on a prepared checkout and extracted Source0.
    files = runpy.run_path(str(root / 'tools/linux-source-archive.py'))['contents']()
    diag = 'crates/ptsr-app/tests/diagnostics.rs'
    files['ptsr-src/' + diag] = (root / diag).read_bytes()
    pairs = sorted((key, hashlib.sha256(value).hexdigest()) for key, value in files.items())
    return hashlib.sha256(json.dumps(pairs, separators=(',', ':')).encode()).hexdigest()


def desktop(root, target, events, before, env):
    manifest = tomllib.loads((root / 'Cargo.toml').read_text('utf8'))
    renderer = manifest['patch']['crates-io']['eframe']['path']
    expected = {
        'ptsr': ('crates/ptsr-app', {'desktop'}),
        'ptsr_desktop': ('crates/ptsr-desktop', set()),
        'ptsr_rdp': ('crates/ptsr-rdp', {'desktop-session'}),
        'eframe': (renderer, {'accesskit', 'default_fonts', 'glow', 'x11', 'wayland'}),
    }
    if not events or events[-1] != {'reason': 'build-finished', 'success': True}:
        raise RuntimeError('incomplete desktop build')
    binary = target / 'debug' / ('ptsr.exe' if os.name == 'nt' else 'ptsr')
    features = {}
    for event in events:
        if event['reason'] != 'compiler-artifact' or event['profile']['test']:
            continue
        item = event['target']
        name = item['name']
        if name not in expected:
            continue
        folder, required = expected[name]
        kind, source = ('bin', 'main.rs') if name == 'ptsr' else ('lib', 'lib.rs')
        if (name in features or item['kind'] != [kind]
                or Path(event['manifest_path']) != root / folder / 'Cargo.toml'
                or Path(item['src_path']) != root / folder / 'src' / source
                or not required.issubset(event['features'])
                or (name == 'ptsr' and Path(event['executable'] or '') != binary)):
            raise RuntimeError('unexpected desktop artifact: ' + name)
        features[name] = sorted(event['features'])
    if features.keys() != expected.keys() or binary.resolve(strict=True) != binary:
        raise RuntimeError('missing desktop artifact')
    if source_id(root) != before:
        raise RuntimeError('desktop inputs changed')
    version = manifest['workspace']['package']['version']
    label = (root / 'PREVIEW_BUILD').read_text('utf8').strip()
    line = f'PTSR {version} ({label})'
    digest = hashlib.sha256(binary.read_bytes()).hexdigest()
    result = subprocess.run([binary, '--version'], env=env, cwd=target, check=True,
                            stdin=subprocess.DEVNULL, capture_output=True, timeout=20)
    if (result.stderr or result.stdout.decode().splitlines() != [line]
            or digest != hashlib.sha256(binary.read_bytes()).hexdigest()):
        raise RuntimeError('desktop identity mismatch')
    return dict(source_sha256=before, binary_sha256=digest, version=line, features=features)
