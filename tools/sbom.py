#!/usr/bin/env python3
"""Offline SBOM generator for PTSR (stdlib only).

Reads Cargo.lock, local member and patch manifests, and the build's own
registry cache. Writes a CycloneDX 1.5 JSON document without network access.
Local packages never borrow a licence from a registry package or vice versa.

Usage:
    python tools/sbom.py --lock Cargo.lock --cargo-home .cargo-local --out docs/SBOM.cdx.json
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import sys
import tarfile
import tomllib
import zlib
from pathlib import Path
from urllib.parse import quote


def load_lock(path: Path) -> list[dict]:
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    packages = data.get("package", [])
    if not packages:
        raise SystemExit("Cargo.lock has no [[package]] entries")
    return packages


def application_version(workspace_root: Path, packages: list[dict]) -> str:
    try:
        with (workspace_root / "Cargo.toml").open("rb") as handle:
            version = tomllib.load(handle)["workspace"]["package"]["version"]
    except (OSError, ValueError, KeyError, TypeError) as exc:
        raise ValueError("missing or malformed workspace version") from exc
    if not isinstance(version, str) or not version.strip() or version != version.strip():
        raise ValueError("invalid workspace version")
    apps = [p.get("version") for p in packages
            if p.get("name") == "ptsr-app" and "source" not in p]
    if apps != [version]:
        raise ValueError("expected one local ptsr-app matching workspace version")
    return version


def license_choice(expression: str | None) -> list[dict]:
    value = (expression or "").strip()
    if not value or value.upper() == "UNKNOWN":
        return [{"license": {"name": "UNKNOWN"}}]
    if value.casefold().startswith("file:") or " ".join(value.upper().split()) == "SEE LICENSE FILE":
        return [{"license": {"name": "SEE LICENSE FILE"}}]
    # Cargo's older dual-license notation. Do not rewrite arbitrary paths.
    pair = [s.strip() for s in value.split("/")]
    if len(pair) == 2 and set(pair) == {"MIT", "Apache-2.0"}:
        value = " OR ".join(pair)
    return [{"expression": value}]


def declared_license(package: dict, workspace_license: str | None = None) -> str | None:
    value = package.get("license")
    # Keep malformed TOML unresolved: coercing it to text would let it pass
    # the strict inventory check. In particular, 1 == True in Python.
    if isinstance(value, dict):
        if value.keys() != {"workspace"} or value["workspace"] is not True:
            return None
        value = workspace_license
    if "license" in package:
        return value if isinstance(value, str) else None
    path = package.get("license-file")
    return "file:" + path if isinstance(path, str) and path.strip() else None


def manifest_package(manifest: Path) -> dict:
    try:
        with manifest.open("rb") as handle:
            package = tomllib.load(handle).get("package")
        return package if isinstance(package, dict) else {}
    except (ValueError, OSError):
        return {}


MAX_ARCHIVE = 128 << 20
MAX_MANIFEST = 1 << 20


def archive_package(archive: Path, name: str, version: str, checksum: str) -> dict:
    """Parse the same bytes that matched Cargo.lock, never a registry/src copy."""
    try:
        if archive.is_symlink() or not archive.is_file():
            return {}
        size = archive.stat().st_size
        if not 0 < size <= MAX_ARCHIVE:
            return {}
        with archive.open("rb") as handle:
            data = handle.read(size + 1)
        if len(data) != size or hashlib.sha256(data).hexdigest() != checksum:
            return {}

        expected = f"{name}-{version}/Cargo.toml"
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tar:
            member = None
            for entry in tar:
                if entry.name != expected:
                    continue
                if member is not None or not entry.isreg() or entry.issparse():
                    return {}
                if not 0 < entry.size <= MAX_MANIFEST:
                    return {}
                member = entry
            if member is None:
                return {}
            raw = tar.extractfile(member)
            if raw is None:
                return {}
            with raw:
                body = raw.read(member.size + 1)
            if len(body) != member.size:
                return {}
            package = tomllib.loads(body.decode("utf-8")).get("package")
            if not isinstance(package, dict) or (package.get("name"), package.get("version")) != (name, version):
                return {}
            return package
    except (tarfile.TarError, ValueError, EOFError, OSError, zlib.error):
        return {}


CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"


def local_licenses(workspace_root: Path) -> dict[tuple[str, str], str]:
    """Keep local lock entries separate from same-version registry packages."""
    index: dict[tuple[str, str], str] = {}
    with (workspace_root / "Cargo.toml").open("rb") as handle:
        root = tomllib.load(handle)
    workspace = root["workspace"]
    patches = root.get("patch", {}).get("crates-io", {})

    def remember(package: dict, *, member: bool = False) -> None:
        if not isinstance(package, dict):
            return
        name, version = package.get("name"), package.get("version")
        if member and isinstance(version, dict):
            if version.keys() != {"workspace"} or version["workspace"] is not True:
                return
            version = workspace["package"]["version"]
        if not isinstance(name, str) or not name or not isinstance(version, str) or not version:
            return
        inherited = workspace["package"].get("license") if member else None
        value = declared_license(package, inherited) or "UNKNOWN"
        key = (name, version)
        # Never resolve conflicting declarations based on directory order.
        previous = index.get(key, value)
        index[key] = value if previous == value else "UNKNOWN"

    # PTSR declares explicit member and patch paths. Do not discover extra
    # packages from old build directories or follow paths supplied by TOML.
    for manifest in workspace_root.glob("crates/*/Cargo.toml"):
        if manifest.parent.relative_to(workspace_root).as_posix() in workspace.get("members", []):
            remember(manifest_package(manifest), member=True)
    for manifest in workspace_root.glob(".cargo-vendor/*/Cargo.toml"):
        package = manifest_package(manifest)
        name = package.get("name")
        patch = patches.get(name) if isinstance(name, str) else None
        if isinstance(patch, dict) and patch.get("path") == manifest.parent.relative_to(workspace_root).as_posix():
            remember(package)
    return index


def registry_archives(cargo_home: Path) -> dict[str, list[Path]]:
    # Index actual directory entries; never treat lock fields as path components
    # or split a filename at a hyphen in a prerelease version.
    archives: dict[str, list[Path]] = {}
    for path in (cargo_home / "registry" / "cache").glob("*/*.crate"):
        archives.setdefault(path.name, []).append(path)
    return archives


def registry_license(archives: dict[str, list[Path]], name: str, version: str,
                     checksum: object) -> str | None:
    if not isinstance(checksum, str) or len(checksum) != 64:
        return None
    for archive in archives.get(f"{name}-{version}.crate", []):
        package = archive_package(archive, name, version, checksum)
        if package:
            return declared_license(package)
    return None


def build(lock: Path, cargo_home: Path, workspace_root: Path) -> tuple[dict, dict]:
    packages = load_lock(lock)
    version_app = application_version(workspace_root, packages)
    licences = local_licenses(workspace_root)
    archives = registry_archives(cargo_home)
    components = []
    missing = []
    file_only = []
    for p in packages:
        name, version = p["name"], p["version"]
        component: dict = {
            "type": "library",
            "name": name,
            "version": version,
            "purl": f"pkg:cargo/{quote(name, safe='')}@{quote(version, safe='')}",
        }
        source = p.get("source")
        checksum = p.get("checksum")
        expression = None
        if source == CRATES_IO:
            component["externalReferences"] = [{"type": "distribution",
                    "url": f"https://crates.io/crates/{quote(name, safe='')}/{quote(version, safe='')}"}]
            expression = registry_license(archives, name, version, checksum)
        elif "source" not in p:
            expression = licences.get((name, version))
        if checksum:
            component["hashes"] = [{"alg": "SHA-256", "content": checksum}]
        component["licenses"] = license_choice(expression)
        marker = component["licenses"][0].get("license", {}).get("name")
        if marker == "UNKNOWN":
            missing.append(f"{name} {version}")
        elif marker == "SEE LICENSE FILE":
            file_only.append(f"{name} {version}")
        components.append(component)
    components.sort(key=lambda c: (c["name"], c["version"]))
    doc = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "tools": [{"vendor": "PTSR", "name": "tools/sbom.py"}],
            "component": {
                "type": "application",
                "name": "ptsr",
                "version": version_app,
                "licenses": license_choice(licences.get(("ptsr-app", version_app))),
            },
        },
        "components": components,
    }
    stats = {
        "packages": len(packages),
        "with_license": len(packages) - len(missing) - len(file_only),
        "file_only_license": len(file_only),
        "file_only": file_only,
        "unknown_license": len(missing),
        "missing": missing,
    }
    return doc, stats


def main() -> int:
    ap = argparse.ArgumentParser(description="Offline CycloneDX SBOM from Cargo.lock")
    ap.add_argument("--lock", default="Cargo.lock")
    ap.add_argument("--cargo-home", default=".cargo-local")
    ap.add_argument("--root", default=".", help="workspace root holding crates/*/Cargo.toml")
    ap.add_argument("--out", default="docs/SBOM.cdx.json")
    args = ap.parse_args()
    doc, stats = build(Path(args.lock), Path(args.cargo_home), Path(args.root))
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(stats, ensure_ascii=False))
    if stats["file_only"]:
        print("FILE-ONLY LICENCES:", ", ".join(stats["file_only"][:20]), file=sys.stderr)
    if stats["missing"]:
        print("UNKNOWN LICENCES:", ", ".join(stats["missing"][:20]), file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())