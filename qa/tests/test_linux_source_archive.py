"""Exercise the private Source0 CLI on a prepared checkout, without rpmbuild."""
import io
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]
TOOL = ROOT / 'tools/linux-source-archive.py'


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
                for src in (ROOT / member / 'src').rglob('*.rs'):
                    name = 'ptsr-src/' + src.relative_to(ROOT).as_posix()
                    reader = tar.extractfile(name)
                    if reader is None:
                        self.fail(name)
                    self.assertEqual(reader.read(), src.read_bytes(), name)
            for path in ('Cargo.lock', 'PREVIEW_BUILD', 'crates/ptsr-app/build.rs',
                         'packaging/linux/ptsr.desktop', 'crates/ptsr-desktop/assets/fonts/LICENSE-OFL-1.1.txt'):
                self.assertIn('ptsr-src/' + path, names)
            self.assertFalse(any(set(n.split('/')) & {'target', 'qa', 'vendor', 'notices', 'tests'} for n in names))
        self.cli('--check', self.archive)
        second = self.tmp / 'second.tar.gz'
        self.cli(second)
        self.assertEqual(second.read_bytes(), self.archive.read_bytes())

    def test_misplaced_artwork(self):
        # A rebuilt archive agrees with a damaged checkout. Change the checkout,
        # not just the archive, and require failure before creating the output.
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
