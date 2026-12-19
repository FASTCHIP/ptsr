"""Offline SBOM regression checks with a synthetic workspace."""
import copy
import importlib.util
import tempfile
import unittest
from pathlib import Path


def load_tool(filename):
    path = Path(__file__).resolve().parents[2] / "tools" / filename
    spec = importlib.util.spec_from_file_location(path.stem, path)
    if spec is None or spec.loader is None:
        raise ImportError(filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class TestInventory(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.home = self.root / "empty"
        self.home.mkdir()
        app = self.root / "crates" / "ptsr-app"
        app.mkdir(parents=True)
        (self.root / "Cargo.toml").write_text(
            '[workspace]\nmembers=["crates/ptsr-app"]\n[workspace.package]\n'
            'version="1.2.3"\nlicense="MIT"\n', encoding="utf-8")
        (app / "Cargo.toml").write_text(
            '[package]\nname="ptsr-app"\nversion.workspace=true\nlicense.workspace=true\n',
            encoding="utf-8")
        self.lock = self.root / "Cargo.lock"
        self.seed("1.2.3")
        self.sbom = load_tool("sbom.py")

    def seed(self, version):
        self.lock.write_text(
            f'[[package]]\nname="ptsr-app"\nversion="{version}"\n', encoding="utf-8")

    def build(self):
        return self.sbom.build(self.lock, self.home, self.root)

    def test_workspace_identity(self):
        doc, _ = self.build()
        self.assertEqual(doc["metadata"]["component"]["version"], "1.2.3")
        self.assertEqual(doc["metadata"]["component"]["licenses"], [{"expression": "MIT"}])

    def test_license_inheritance(self):
        doc, stats = self.build()
        self.assertEqual(doc["components"][0]["licenses"], [{"expression": "MIT"}])
        self.assertEqual(stats["missing"], [])

    def test_invalid_declarations_cannot_resolve_a_license(self):
        manifest = self.root / "crates/ptsr-app/Cargo.toml"
        header = '[package]\nname="ptsr-app"\nversion.workspace=true\n'
        unknown = [{"license": {"name": "UNKNOWN"}}]
        for declaration in (
            'license.workspace="false"', 'license.workspace=1', 'license.workspace=false',
            'license={workspace=true,extra=1}', 'license=42', 'license=["MIT"]',
            'license=true', 'license-file=1',
        ):
            with self.subTest(declaration=declaration):
                manifest.write_text(header + declaration + "\n", encoding="utf-8")
                doc, stats = self.build()
                self.assertEqual(stats["missing"], ["ptsr-app 1.2.3"])
                self.assertEqual(doc["components"][0]["licenses"], unknown)
                self.assertEqual(doc["metadata"]["component"]["licenses"], unknown)
        manifest.write_text(header + 'license.workspace=true\n', encoding="utf-8")
        self.assertEqual(self.build()[0]["components"][0]["licenses"], [{"expression": "MIT"}])
        self.assertIsNone(self.sbom.declared_license({"license": {"workspace": True}}, 42))

    def test_local_identity_never_falls_back_to_registry(self):
        app = self.root / "crates/ptsr-app/Cargo.toml"
        cached = self.home / "registry/src/index/ptsr-app-1.2.3/Cargo.toml"
        cached.parent.mkdir(parents=True)
        header = '[package]\nname="ptsr-app"\n'
        cached.write_text(header + 'version="1.2.3"\nlicense="Apache-2.0"\n', encoding="utf-8")
        for version in (None, '1', '1.0', 'false', '"true"', '[true]'):
            with self.subTest(version=version):
                if version is None:
                    app.unlink()
                else:
                    app.write_text(header + f'version.workspace={version}\nlicense="MIT"\n',
                                   encoding="utf-8")
                doc, stats = self.build()
                self.assertEqual(stats["missing"], ["ptsr-app 1.2.3"])
                for row in (doc["components"][0], doc["metadata"]["component"]):
                    self.assertEqual(row["licenses"], [{"license": {"name": "UNKNOWN"}}])
        app.write_text(header + 'version.workspace=true\nlicense.workspace=true\n', encoding="utf-8")
        self.assertEqual(self.build()[0]["components"][0]["licenses"], [{"expression": "MIT"}])

    def test_registry_identity_ignores_local_manifests(self):
        with self.lock.open("a", encoding="utf-8") as lock:
            lock.write('[[package]]\nname="dep"\nversion="1.0.0"\n'
                       'source="registry+https://github.com/rust-lang/crates.io-index"\n')
        root = self.root / "Cargo.toml"
        root.write_text(root.read_text(encoding="utf-8").replace(
            '["crates/ptsr-app"]', '["crates/ptsr-app", "crates/dep"]'), encoding="utf-8")
        local = self.root / "crates/dep/Cargo.toml"
        cached = self.home / "registry/src/index/dep-1.0.0/Cargo.toml"
        header = '[package]\nname="dep"\nversion="1.0.0"\n'
        local.parent.mkdir()
        local.write_text(header + 'license="MIT"\n', encoding="utf-8")
        self.assertEqual(self.build()[1]["missing"], ["dep 1.0.0"])
        cached.parent.mkdir(parents=True)
        cached.write_text(header + 'license="Apache-2.0"\n', encoding="utf-8")
        self.assertEqual(self.build()[1]["missing"], ["dep 1.0.0"])

    @staticmethod
    def crate(*entries):
        import io
        import tarfile

        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode="w:gz") as tar:
            for path, data in entries:
                info = tarfile.TarInfo(path)
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
        return buffer.getvalue()

    def registry_entry(self, name, version, data):
        import hashlib

        self.seed("1.2.3")
        with self.lock.open("a", encoding="utf-8") as lock:
            lock.write(f'[[package]]\nname="{name}"\nversion="{version}"\n'
                       'source="registry+https://github.com/rust-lang/crates.io-index"\n'
                       f'checksum="{hashlib.sha256(data).hexdigest()}"\n')
        archive = self.home / "registry/cache/a" / f"{name}-{version}.crate"
        archive.parent.mkdir(parents=True, exist_ok=True)
        archive.write_bytes(data)
        return archive

    def test_registry_uses_locked_bytes_not_extracted_sources_or_cache_order(self):
        name, version = "dep-core", "1.0.0-rc.2+demo"
        path = f"{name}-{version}/Cargo.toml"
        body = f'[package]\nname="{name}"\nversion="{version}"\nlicense="MIT"\n'.encode()
        other = body.replace(b"MIT", b"Apache-2.0")
        good, bad = self.crate((path, body)), self.crate((path, other))
        first = self.registry_entry(name, version, good)
        second = first.parent.parent / "b" / first.name
        second.parent.mkdir()
        unpacked = self.home / "registry/src/a" / path
        unpacked.parent.mkdir(parents=True)
        unpacked.write_bytes(other)
        for valid, stale in ((first, second), (second, first)):
            valid.write_bytes(good)
            stale.write_bytes(bad)
            doc, stats = self.build()
            self.assertEqual(stats["missing"], [])
            self.assertEqual(doc["components"][0]["licenses"], [{"expression": "MIT"}])
            valid.unlink()
            self.assertEqual(self.build()[1]["missing"], [f"{name} {version}"])

    def test_registry_requires_unique_exact_manifest_and_identity(self):
        path = "dep-1.0.0/Cargo.toml"
        body = b'[package]\nname="dep"\nversion="1.0.0"\nlicense="MIT"\n'
        correct = (path, body)
        alternate = (path, body.replace(b"MIT", b"Apache-2.0"))
        for entries in ((correct, alternate), (alternate, correct), (correct, correct),
                        (("other/Cargo.toml", body),), ((path, body.replace(b"dep", b"x")),),
                        ((path, body.replace(b"1.0.0", b"1.0.1")),), ((path, body + b"#\xff"),),
                        ((path, body + b"#" * (1 << 20)),)):
            with self.subTest(count=len(entries), size=len(entries[0][1]), root=entries[0][0]):
                self.registry_entry("dep", "1.0.0", self.crate(*entries))
                self.assertEqual(self.build()[1]["missing"], ["dep 1.0.0"])
        archive = self.registry_entry("dep", "1.0.0", self.crate(correct, ("dep-1.0.0/docs/Cargo.toml", b"")))
        self.assertEqual(self.build()[0]["components"][0]["licenses"], [{"expression": "MIT"}])
        archive.write_bytes(self.crate(alternate))
        self.assertEqual(self.build()[1]["missing"], ["dep 1.0.0"])

    def test_only_declared_members_inherit_and_conflicts_stay_unresolved(self):
        root = self.root / "Cargo.toml"
        template = root.read_text(encoding="utf-8")
        for folder, license_field in (("other", 'license="Apache-2.0"'),
                                      ("copy", 'license.workspace=true')):
            directory = self.root / "crates" / folder
            directory.mkdir()
            (directory / "Cargo.toml").write_text(
                '[package]\nname="ptsr-app"\nversion.workspace=true\n' + license_field + "\n",
                encoding="utf-8")
        self.assertEqual(self.build()[0]["metadata"]["component"]["licenses"], [{"expression": "MIT"}])
        root.write_text(template.replace('["crates/ptsr-app"]',
                                         '["crates/ptsr-app", "crates/other", "crates/copy"]'),
                        encoding="utf-8")
        self.assertEqual(self.build()[1]["missing"], ["ptsr-app 1.2.3"])

    def test_repeat(self):
        self.assertEqual(self.build(), self.build())

    def test_mismatch(self):
        self.seed("9.9.9")
        with self.assertRaises(ValueError):
            self.build()

    def test_choices(self):
        choice = self.sbom.license_choice
        for text in (None, " ", "UNKNOWN"):
            self.assertEqual(choice(text), [{"license": {"name": "UNKNOWN"}}])
        for text in ("file:private.txt", " File:notice.txt ", "\tFILE:license"):
            with self.subTest(text=text):
                self.assertEqual(choice(text), [{"license": {"name": "SEE LICENSE FILE"}}])
        self.assertEqual(choice("LicenseRef-file"), [{"expression": "LicenseRef-file"}])
        self.assertEqual(choice("MIT/Apache-2.0"), [{"expression": "MIT OR Apache-2.0"}])
        self.assertEqual(choice("Apache-2.0/MIT"), [{"expression": "Apache-2.0 OR MIT"}])

    def test_file_only_and_unknown_are_not_resolved(self):
        import json
        import subprocess
        import sys

        with self.lock.open("a", encoding="utf-8") as lock:
            for name in ("file-only", "placeholder", "absent"):
                lock.write(f'[[package]]\nname="{name}"\nversion="1.0.0"\n')
        with (self.root / "Cargo.toml").open("a", encoding="utf-8") as root:
            root.write('[patch.crates-io]\nfile-only={path=".cargo-vendor/file-only"}\n'
                       'placeholder={path=".cargo-vendor/placeholder"}\n')
        for name, field in [("file-only", 'license-file="example.txt"'),
                            ("placeholder", 'license=" See  License File "')]:
            directory = self.root / ".cargo-vendor" / name
            directory.mkdir(parents=True)
            (directory / "Cargo.toml").write_text(
                f'[package]\nname="{name}"\nversion="1.0.0"\n{field}\n', encoding="utf-8")
        inventory = self.root / "inventory.json"
        tools = Path(__file__).resolve().parents[2] / "tools"
        run = [sys.executable, "-I", "-B"]
        result = subprocess.run(run + [str(tools / "sbom.py"), "--cargo-home", str(self.home),
                                       "--out", str(inventory)], cwd=self.root, capture_output=True,
                                text=True, timeout=15, check=True)
        stats = json.loads(result.stdout)
        self.assertEqual(stats["with_license"], 1)
        self.assertEqual(stats["unknown_license"], 1)
        self.assertEqual(stats["missing"], ["absent 1.0.0"])
        self.assertEqual(stats["file_only_license"], 2)
        self.assertEqual(stats["file_only"], ["file-only 1.0.0", "placeholder 1.0.0"])
        self.assertIn("FILE-ONLY LICENCES:", result.stderr)
        self.assertNotIn("example.txt", result.stderr)
        rows = {c["name"]: c["licenses"] for c in json.loads(inventory.read_bytes())["components"]}
        for name in ("file-only", "placeholder"):
            self.assertEqual(rows[name], [{"license": {"name": "SEE LICENSE FILE"}}])
        verify = run + [str(tools / "verify-preview-sbom.py"), str(inventory)]
        normal = subprocess.run(verify, cwd=self.root, capture_output=True, text=True, timeout=15, check=True)
        self.assertIn("unresolved licenses: 3", normal.stdout)
        strict = subprocess.run(verify + ["--require-licenses"], cwd=self.root, capture_output=True,
                                text=True, timeout=15)
        self.assertEqual(strict.returncode, 2)
        self.assertIn("unresolved license count: 3", strict.stderr)

    def test_source_license_cli(self):
        import json
        import subprocess
        import sys

        path = "dep-1.0.0/Cargo.toml"
        body = b'[package]\nname="dep"\nversion="1.0.0"\nlicense="MIT / Apache-2.0"\n'
        archive = self.registry_entry("dep", "1.0.0", self.crate((path, body)))
        with self.lock.open("a", encoding="utf-8") as lock:
            lock.write('[[package]]\nname="patched"\nversion="1.0.0"\n')
        with (self.root / "Cargo.toml").open("a", encoding="utf-8") as root:
            root.write('[patch.crates-io]\npatched={path=".cargo-vendor/patched"}\n')
        patch = self.root / ".cargo-vendor/patched/Cargo.toml"
        patch.parent.mkdir(parents=True)
        patch.write_text('[package]\nname="patched"\nversion="1.0.0"\nlicense="ISC"\n', encoding="utf-8")
        doc, _ = self.build()
        doc["components"].reverse()
        inventory = self.root / "inventory.json"
        tool = Path(__file__).resolve().parents[2] / "tools/verify-preview-sbom.py"
        args = [sys.executable, "-I", "-B", "-S", str(tool), str(inventory), "--lock", str(self.lock)]
        sources = ["--check-license-sources", str(self.home)]

        def run(sample, flags, error=None):
            inventory.write_text(json.dumps(sample), encoding="utf-8")
            result = subprocess.run(args + flags, cwd=self.home, capture_output=True, text=True, timeout=15)
            if error is None:
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stderr, "")
            else:
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn(error, result.stderr.splitlines()[-1])
                self.assertEqual(result.stdout, "")

        run(doc, sources)
        for name in ("dep", "patched", "ptsr-app"):
            bad = copy.deepcopy(doc)
            row, = [c for c in bad["components"] if c["name"] == name]
            row["licenses"] = [{"expression": "BSD-3-Clause"}]
            if name == "ptsr-app":
                bad["metadata"]["component"]["licenses"] = row["licenses"]
            run(bad, ["--require-licenses"])
            run(bad, sources, f"license declaration mismatch: ('{name}',")
        archive.write_bytes(self.crate((path, body.replace(b"MIT", b"BSD-2-Clause"))))
        run(doc, ["--require-licenses"])
        run(doc, sources, "unresolved source license: ('dep',")
        archive.write_bytes(b"")
        unresolved, _ = self.build()
        run(unresolved, sources, "unresolved license count: 1")

    def test_application_license_must_match_local_package(self):
        verify = load_tool("verify-preview-sbom.py").verify
        with self.lock.open("a", encoding="utf-8") as lock:
            lock.write('[[package]]\nname="ptsr-app"\nversion="0.9.0"\n'
                       'source="registry+https://example.invalid"\n')
        doc, _ = self.build()
        packages = self.sbom.load_lock(self.lock)
        for rows in (doc["components"], list(reversed(doc["components"]))):
            doc["components"] = rows
            verify(doc, packages)
            for choice in (None, [], [{"expression": "Apache-2.0"}],
                           [{"license": {"name": "UNKNOWN"}}]):
                with self.subTest(first=rows[0]["version"], choice=choice):
                    bad = copy.deepcopy(doc)
                    app = bad["metadata"]["component"]
                    if choice is None:
                        del app["licenses"]
                    else:
                        app["licenses"] = choice
                    with self.assertRaisesRegex(ValueError, "application license"):
                        verify(bad, packages)

    def test_strict_cli_rejects_placeholder_expressions(self):
        import json
        import subprocess
        import sys

        tool = Path(__file__).resolve().parents[2] / "tools" / "verify-preview-sbom.py"
        inventory = self.root / "inventory.json"
        args = [sys.executable, "-I", "-B", str(tool), str(inventory), "--lock", str(self.lock)]
        doc, _ = self.build()
        for choice, count in [
            ({"expression": "MIT OR Apache-2.0"}, 0),
            ({"expression": "UNKNOWN"}, 1),
            ({"expression": " UnKnOwN "}, 1),
            ({"expression": "see  License  File"}, 1),
            ({"expression": "file:license.txt"}, 1),
            ({"expression": " \tFiLe: notice.txt "}, 1),
            ({"expression": "LicenseRef-file"}, 0),
            ({"license": {"name": "SEE LICENSE FILE"}}, 1),
        ]:
            with self.subTest(choice=choice):
                doc["components"][0]["licenses"] = [choice]
                doc["metadata"]["component"]["licenses"] = [copy.deepcopy(choice)]
                inventory.write_text(json.dumps(doc), encoding="utf-8")
                normal = subprocess.run(args, capture_output=True, text=True, timeout=15)
                self.assertEqual(normal.returncode, 0, normal.stderr)
                self.assertIn(f"unresolved licenses: {count}", normal.stdout)
                strict = subprocess.run(args + ["--require-licenses"], capture_output=True,
                                        text=True, timeout=15)
                self.assertEqual(strict.returncode, 2 if count else 0, strict.stderr)
                if count:
                    self.assertIn("unresolved license count: 1", strict.stderr)

    def test_cli_rejects_ambiguous_json(self):
        import json
        import subprocess
        import sys

        tool = Path(__file__).resolve().parents[2] / "tools" / "verify-preview-sbom.py"
        inventory = self.root / "inventory.json"
        doc, _ = self.build()
        original = json.dumps(doc)
        component = json.dumps(doc["components"][0])
        self.assertEqual(original.count(component), 1)
        nested = original.replace(component, r'{"n\u0061me": "discarded", ' + component[1:])
        top = '{"components": [], ' + original[1:]
        for mutant in (nested, top):
            self.assertEqual(json.loads(mutant), doc)
        cases = [(original, None), (top, "duplicate"), (nested, "duplicate")]
        for constant in ("NaN", "Infinity", "-Infinity"):
            cases.append(('{"extra": ' + constant + ', ' + original[1:], "non-standard"))
        for flags in ([], ["--require-licenses"]):
            args = [sys.executable, "-I", "-B", str(tool), str(inventory), "--lock", str(self.lock), *flags]
            for i, (text, error) in enumerate(cases):
                with self.subTest(case=i, flags=flags):
                    inventory.write_bytes(text.encode("utf-8-sig"))
                    result = subprocess.run(args, capture_output=True, text=True, timeout=15)
                    self.assertEqual(result.returncode, 2 if error else 0, result.stderr)
                    if error:
                        self.assertIn(error, result.stderr)
                        self.assertNotIn("discarded", result.stderr)
                        self.assertEqual(result.stdout, "")
                    else:
                        self.assertIn("unresolved licenses: 0", result.stdout)

    def test_distribution_is_bound_to_the_locked_source_and_version(self):
        with self.lock.open("a", encoding="utf-8") as f:
            for version, registry in (("1.0.0-rc.2+build.5", "github.com/rust-lang/crates.io-index"),
                                      ("1.0.0", "example.invalid")):
                f.write(f'[[package]]\nname="alpha-beta"\nversion="{version}"\n'
                        f'checksum="{"a" * 64}"\nsource="registry+https://{registry}"\n')
        verify = load_tool("verify-preview-sbom.py").verify
        packages = self.sbom.load_lock(self.lock)
        doc, _ = self.build()
        field = "externalReferences"
        link = {"type": "distribution", "url": "https://crates.io/crates/alpha-beta/1.0.0-rc.2%2Bbuild.5"}
        other, registry, local = doc["components"]
        self.assertEqual(registry[field], [link])
        for row in (other, local, doc["metadata"]["component"]):
            self.assertNotIn(field, row)
        for order in (packages, packages[::-1]):
            verify(doc, order)
            verify({**doc, "components": doc["components"][::-1]}, order)
        for index, row in enumerate((registry, other, local, doc["metadata"]["component"])):
            invalid = [None, [], [link]] if row is not registry else [
                None, [], [link, link], [dict(link, type="website")],
                [dict(link, url=link["url"].replace("%2B", "+"))], [dict(link, comment="extra")],
            ]
            for value in invalid:
                with self.subTest(index=index, value=value):
                    row[field] = value
                    with self.assertRaisesRegex(ValueError, "externalReferences"):
                        verify(doc, packages)
            del row[field]
            if row is registry:
                with self.subTest(missing=True), self.assertRaisesRegex(ValueError, "externalReferences"):
                    verify(doc, packages)
                row[field] = [link]
        verify(doc, packages)

    def test_inventory_revision_is_not_the_application_version(self):
        doc, _ = self.build()
        verify = load_tool("verify-preview-sbom.py").verify
        packages = self.sbom.load_lock(self.lock)
        self.assertIs(type(doc["version"]), int)
        self.assertEqual(doc["version"], 1)
        verify(doc, packages)
        for value in (None, False, True, 1.0, "1", "1.2.3", 0, 2, [], {}):
            with self.subTest(value=repr(value)), self.assertRaisesRegex(ValueError, "inventory version"):
                verify(dict(doc, version=value), packages)
        del doc["version"]
        with self.assertRaisesRegex(ValueError, "inventory version"):
            verify(doc, packages)

    def test_inventory_component_roles(self):
        with self.lock.open("a", encoding="utf-8") as f:
            f.write('[[package]]\nname="z-dep"\nversion="1.0.0"\n')
        doc, _ = self.build()
        verify = load_tool("verify-preview-sbom.py").verify
        packages = self.sbom.load_lock(self.lock)
        verify(doc, packages)
        for index in (None, 0, 1):
            expected = "application" if index is None else "library"
            wrong = "library" if index is None else "application"
            for value in (wrong, expected.upper(), True, None):
                with self.subTest(index=index, value=value):
                    bad = copy.deepcopy(doc)
                    row = bad["metadata"]["component"] if index is None else bad["components"][index]
                    self.assertEqual(row.pop("type"), expected)
                    if value is not None:
                        row["type"] = value
                    with self.assertRaisesRegex(ValueError, "component type"):
                        verify(bad, packages)

    def test_named_license_cannot_also_claim_an_identifier(self):
        with self.lock.open("a", encoding="utf-8") as f:
            f.write('[[package]]\nname="dep"\nversion="1.0.0"\n')
        doc, _ = self.build()
        verify = load_tool("verify-preview-sbom.py").verify
        packages = self.sbom.load_lock(self.lock)
        named = doc["components"][0]["licenses"][0]["license"]
        self.assertEqual(named, {"name": "UNKNOWN"})
        verify(doc, packages)
        for identifier in ("MIT", None):
            named["id"] = identifier
            with self.subTest(identifier=identifier), self.assertRaisesRegex(ValueError, "license choice"):
                verify(doc, packages)

    def test_all_versions_and_hashes(self):
        with self.lock.open("a", encoding="utf-8") as f:
            for i in (1, 2):
                f.write(f'[[package]]\nname="dep"\nversion="{i}.0.0+build"\n'
                        f'checksum="{str(i)*64}"\nsource="registry+https://example.invalid"\n')
        verify = load_tool("verify-preview-sbom.py").verify
        packages = self.sbom.load_lock(self.lock)
        doc, stats = self.build()
        self.assertEqual(stats["unknown_license"], 2)
        verify(doc, packages)
        rows = doc["components"]
        for mutate in (
            lambda c: c.pop(), lambda c: c.append(rows[0]),
            lambda c: c[0].update(name="extra"), lambda c: c[0].update(purl="wrong"),
            lambda c: c[0].update(hashes=[]), lambda c: c[-1].update(hashes=rows[0]["hashes"]),
            lambda c: c[0]["hashes"][0].update(content="0" * 64),
            lambda c: c[0].update(licenses=[{"license": {"expression": "MIT"}}]),
        ):
            bad = copy.deepcopy(doc)
            mutate(bad["components"])
            with self.assertRaises(ValueError):
                verify(bad, packages)


if __name__ == "__main__":
    unittest.main()
