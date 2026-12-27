"""Exercise the private Source0 CLI on a prepared checkout, without rpmbuild."""
import io
import re
import runpy
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]
TOOL = ROOT / 'tools/linux-source-archive.py'


class LinuxCargoErrors(unittest.TestCase):
    def test_missing_offline_dependency_before_rustc(self):
        describe = runpy.run_path(str(ROOT / 'tools/check-linux-ci.py'))['cargo_errors']
        # Cargo 1.94 panics here without emitting a compiler-message event.
        stderr = (b"thread 'main' panicked at /private/cargo/mod.rs:1202:14:\n"
                  b'packages downloaded: failed to download `windows v0.62.2`\n'
                  b'Caused by:\n    attempting to make an HTTP request, but --frozen was specified\n')
        self.assertEqual(describe(b'', stderr), 'missing cached package: windows v0.62.2')
        self.assertNotIn('private', describe(b'', stderr.replace(b'windows', b'/private/crate')))


class SourceArchive(unittest.TestCase):
    def cli(self, *args, error=None, tool=TOOL):
        proc = subprocess.run([sys.executable, '-I', '-B', tool, *args], cwd=self.tmp,
                              capture_output=True, text=True, encoding='utf8')
        if error is None:
            self.assertEqual(proc.returncode, 0, proc.stderr)
        else:
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn(error, proc.stderr)

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.tmp = Path(temp.name)
        self.archive = self.tmp / 'ptsr-src.tar.gz'
        self.cli(self.archive)
        self.manifest = tomllib.loads((ROOT / 'Cargo.toml').read_text(encoding='utf8'))

    def test_linux_report_last_link(self):
        from types import SimpleNamespace
        from unittest.mock import patch

        ci = runpy.run_path(str(ROOT / 'tools/check-linux-ci.py'))
        publish = ci['publish_report']
        link = ci['os'].link
        for fault in ('artifact', 'receipt', 'replaced', 'none'):
            with self.subTest(fault=fault):
                out = self.tmp.resolve() / fault
                target = out / 'target'
                target.mkdir(parents=True)
                files = {name: target / name for name in ('ptsr', *ci['INTEGRATION'])}
                for name, path in files.items():
                    path.write_bytes(name.encode())
                artifacts = {k: dict(path=k, sha256=ci['sha'](p)) for k, p in files.items()}
                report = dict(linux_tools=ci['linux_tools'](ROOT), artifacts=artifacts)
                identity = dict(verify_preview_report=lambda *a, **kw: None,
                                verify_report_inputs=lambda *a: None,
                                verify_preview_files=lambda *a, **kw: None,
                                preview_receipt=lambda *a: b'preview',
                                linux_diagnostics_receipt=lambda *a: b'diagnostics')
                receipt = out / 'linux-diagnostics.sha256'
                marker = out / 'linux.json'

                def install(src, dst):
                    link(src, dst)
                    if dst == marker:
                        if fault == 'artifact':
                            files['ptsr'].write_bytes(b'changed')
                        elif fault == 'receipt':
                            receipt.write_bytes(b'changed')
                        elif fault == 'replaced':
                            receipt.unlink()
                            receipt.write_bytes(b'diagnostics')

                def record():
                    publish(ROOT, out, identity, files, b'p', report, diagnostics_raw=b'd')

                api = SimpleNamespace(path=ci['os'].path, link=install)
                with patch.dict(publish.__globals__, os=api):
                    if fault == 'none':
                        record()
                        self.assertTrue(marker.is_file())
                        self.assertEqual(receipt.read_bytes(), b'diagnostics')
                    else:
                        with self.assertRaises(RuntimeError):
                            record()
                        kept = {target}
                        if fault != 'artifact':
                            kept.add(receipt)
                            expected = b'changed' if fault == 'receipt' else b'diagnostics'
                            self.assertEqual(receipt.read_bytes(), expected)
                        self.assertEqual(set(out.iterdir()), kept)

    def test_report_version(self):
        identity = runpy.run_path(str(ROOT / 'tools/ci-desktop.py'))
        verify = identity['verify_report_inputs']
        package = self.manifest['workspace']['package']['version']
        label = (ROOT / 'PREVIEW_BUILD').read_text('utf8').strip()
        version = f'PTSR {package} ({label})'
        desktop = dict(source_sha256=identity['source_id'](ROOT), version=version)
        report = dict(sources=identity['report_sources'](ROOT), desktop=desktop)
        verify(ROOT, report)
        for value in (None, '', version + ' ', f'PTSR {package} ({label}-old)',
                      f'PTSR {package}-old ({label})'):
            with self.subTest(value=value):
                desktop['version'] = value
                with self.assertRaisesRegex(RuntimeError, 'desktop report version mismatch'):
                    verify(ROOT, report)
        del desktop['version']
        with self.assertRaisesRegex(RuntimeError, 'desktop report version mismatch'):
            verify(ROOT, report)

    def test_build_inputs(self):
        with tarfile.open(self.archive, 'r:gz') as tar:
            self.assertEqual(tar.getnames(), sorted(tar.getnames()))
            names = set(tar.getnames())
            patch = self.manifest['patch']['crates-io']['virtual-file-transfer']['path']
            windows = ROOT / patch / 'src/windows'
            self.assertIn(f'ptsr-src/{patch}/src/windows/stream.rs', names)
            self.assertTrue((windows / 'stream/tests/mod.rs').is_file())
            for src in windows.rglob('*.rs'):
                name = 'ptsr-src/' + src.relative_to(ROOT).as_posix()
                if src.is_relative_to(windows / 'stream/tests'):
                    self.assertNotIn(name, names)
                else:
                    self.assertIn(name, names)
            self.assertEqual(len(names), len(tar.getmembers()))
            for patch in self.manifest['patch']['crates-io'].values():
                for file in ('Cargo.toml', 'src/lib.rs'):
                    name = f"ptsr-src/{patch['path']}/{file}"
                    self.assertTrue(name in names, name)
            for member in self.manifest['workspace']['members']:
                # Check literal compile-time inputs independently of the archive allowlist.
                build = ROOT / member / 'build.rs'
                if build.is_file():
                    self.assertIn('ptsr-src/' + build.relative_to(ROOT).as_posix(), names)
                for src in (ROOT / member / 'src').rglob('*.rs'):
                    name = 'ptsr-src/' + src.relative_to(ROOT).as_posix()
                    reader = tar.extractfile(name)
                    if reader is None:
                        self.fail(name)
                    self.assertEqual(reader.read(), src.read_bytes(), name)
                    for literal in re.findall(r'include_(?:bytes|str)!\(\s*"([^"]+)"', src.read_text('utf8')):
                        embedded = (src.parent / literal).resolve()
                        key = 'ptsr-src/' + embedded.relative_to(ROOT).as_posix()
                        self.assertIn(key, names, name)
                        self.assertEqual(tar.extractfile(key).read(), embedded.read_bytes(), key)
            for path in ('Cargo.toml', 'Cargo.lock', 'PREVIEW_BUILD', 'LICENSE',
                         'crates/ptsr-app/Cargo.toml', 'crates/ptsr-model/Cargo.toml',
                         'crates/ptsr-app/build.rs', 'crates/ptsr-app/ptsr.rc',
                         'crates/ptsr-desktop/assets/ptsr.png', 'crates/ptsr-desktop/assets/ptsr.ico',
                         'packaging/linux/ptsr.desktop', 'crates/ptsr-desktop/assets/fonts/LICENSE-OFL-1.1.txt'):
                self.assertIn('ptsr-src/' + path, names)
                self.assertEqual(tar.extractfile('ptsr-src/' + path).read(), (ROOT / path).read_bytes(), path)
            spec = (ROOT / 'packaging/linux/ptsr.spec').read_text(encoding='utf8')
            rpm = next(line.split()[1] for line in spec.splitlines() if line.startswith('Version:'))
            self.assertEqual(rpm.replace('~', '-'), self.manifest['workspace']['package']['version'])
            app = tomllib.loads(tar.extractfile('ptsr-src/crates/ptsr-app/Cargo.toml').read().decode('utf8'))
            self.assertEqual([b['path'] for b in app['bin'] if b['name'] == 'ptsr'], ['src/main.rs'])
            self.assertIn('ptsr-src/crates/ptsr-app/src/main.rs', names)
            self.assertFalse(any(set(n.split('/')) & {'target', 'qa', 'vendor', 'notices', 'tests'} for n in names))
        self.cli('--check', self.archive)
        second = self.tmp / 'second.tar.gz'
        self.cli(second)
        self.assertEqual(second.read_bytes(), self.archive.read_bytes())

    def copy_checkout(self):
        # Change only a throwaway checkout, never the prepared workspace.
        copy = self.tmp / 'checkout'
        tool = copy / 'tools' / TOOL.name
        tool.parent.mkdir(parents=True)
        tool.write_bytes(TOOL.read_bytes())
        with tarfile.open(self.archive, 'r:gz') as archive:
            for member in archive:
                path = Path(member.name).relative_to('ptsr-src')
                self.assertNotIn('..', path.parts)
                dest = copy / path
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes((ROOT / path).read_bytes())
        self.cli('--check', self.archive, tool=tool)
        return copy, tool

    def test_cli_identity_inputs(self):
        copy, tool = self.copy_checkout()
        model = Path('crates/ptsr-model/Cargo.toml')
        original = (copy / model).read_bytes()
        stale = original.replace(b'\nversion.workspace = true', b'\nversion = "0.0.1"')
        self.assertNotEqual(stale, original)
        for path, data, error in [(model, stale, 'CLI version mismatch'),
                                  (Path('PREVIEW_BUILD'), b' \r\n', 'invalid PREVIEW_BUILD')]:
            with self.subTest(path=path):
                dest = copy / path
                output = self.tmp / (path.name + '.tar.gz')
                try:
                    dest.write_bytes(data)
                    self.cli(output, error=error, tool=tool)
                    self.assertFalse(output.exists())
                    self.cli('--check', self.archive, error=error, tool=tool)
                finally:
                    dest.write_bytes((ROOT / path).read_bytes())
        self.cli('--check', self.archive, tool=tool)

    def test_launcher_agrees_with_rpm(self):
        copy, tool = self.copy_checkout()
        launcher = copy / 'packaging/linux/ptsr.desktop'
        original = launcher.read_text(encoding='utf8')
        for key, value, wrong in [('Exec', 'ptsr', 'other'), ('Icon', 'ptsr', 'old'),
                                  ('Type', 'Application', 'Link'), ('Terminal', 'false', 'true')]:
            good = f'{key}={value}\n'
            self.assertEqual(original.count(good), 1)
            for variant in (f'{key}={wrong}\n', '', good + good):
                with self.subTest(key=key, variant=variant):
                    launcher.write_text(original.replace(good, variant), encoding='utf8')
                    output = self.tmp / 'bad-launcher.tar.gz'
                    self.cli(output, error='invalid desktop launcher', tool=tool)
                    self.assertFalse(output.exists())
                    self.cli('--check', self.archive, error='invalid desktop launcher', tool=tool)
        launcher.write_bytes((ROOT / 'packaging/linux/ptsr.desktop').read_bytes())
        self.cli('--check', self.archive, tool=tool)

    def test_misplaced_artwork(self):
        copy, tool = self.copy_checkout()
        icons = Path('crates/ptsr-desktop/assets')
        for name, other in [('ptsr.png', 'session-icons.png'), ('session-icons.png', 'ptsr.png')]:
            with self.subTest(name=name):
                path = icons / name
                dest = copy / path
                dest.write_bytes((ROOT / icons / other).read_bytes())
                output = self.tmp / (name + '.tar.gz')
                message = 'unexpected artwork: ' + path.as_posix()
                try:
                    self.cli(output, error=message, tool=tool)
                    self.assertFalse(output.exists())
                    self.cli('--check', self.archive, error=message, tool=tool)
                finally:
                    dest.write_bytes((ROOT / path).read_bytes())
        self.cli('--check', self.archive, tool=tool)

    def test_eframe_default_icon(self):
        copy, tool = self.copy_checkout()
        patch = self.manifest['patch']['crates-io']['eframe']['path']
        path = Path(patch) / 'data/icon.png'
        asset = copy / path
        original = asset.read_bytes()
        with tarfile.open(self.archive, 'r:gz') as archive:
            self.assertEqual(archive.extractfile('ptsr-src/' + path.as_posix()).read(), original)
        # A valid PNG is not necessarily the file referenced by the pinned eframe.
        other = (copy / 'crates/ptsr-desktop/assets/ptsr.png').read_bytes()
        self.assertNotEqual(original, other)
        for variant, data in [('launcher', other), ('damaged', original[:-1] + bytes([original[-1] ^ 1]))]:
            with self.subTest(variant=variant):
                asset.write_bytes(data)
                output = self.tmp / (variant + '.tar.gz')
                message = 'unexpected artwork: ' + path.as_posix()
                self.cli(output, error=message, tool=tool)
                self.assertFalse(output.exists())
                self.cli('--check', self.archive, error=message, tool=tool)
        asset.write_bytes(original)
        self.cli('--check', self.archive, tool=tool)


    def test_truncated_gzip(self):
        self.archive.write_bytes(self.archive.read_bytes()[:-8])
        self.cli('--check', self.archive, error='error:')

    def test_incomplete_or_altered(self):
        patch = self.manifest['patch']['crates-io']['eframe']['path']
        lib = f'ptsr-src/{patch}/src/lib.rs'
        stream = self.manifest['patch']['crates-io']['virtual-file-transfer']['path']
        for variant, name in [('omit', lib), ('change', 'ptsr-src/Cargo.lock'),
                              ('omit', f'ptsr-src/{stream}/src/windows/stream.rs'),
                              ('omit', 'ptsr-src/crates/ptsr-app/src/main.rs'),
                              ('duplicate', lib), ('link', lib)]:
            with self.subTest(variant=variant, name=name):
                bad = self.tmp / 'changed.tar.gz'
                with tarfile.open(self.archive, 'r:gz') as src, tarfile.open(bad, 'w:gz') as out:
                    for entry in src:
                        if entry.name == name:
                            if variant == 'omit':
                                continue
                            if variant == 'duplicate':
                                out.addfile(entry, src.extractfile(entry))
                            if variant == 'change':
                                out.addfile(entry, io.BytesIO(b'x' * entry.size))
                                continue
                            if variant == 'link':
                                entry.type = tarfile.SYMTYPE
                                entry.size = 0
                                entry.linkname = 'Cargo.toml'
                                out.addfile(entry)
                                continue
                        out.addfile(entry, src.extractfile(entry))
                self.cli('--check', bad, error=name)


if __name__ == '__main__':
    unittest.main()
