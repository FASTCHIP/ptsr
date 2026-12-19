#!/usr/bin/env python3
"""Offline consistency check of the PTSR lock inventory, not a signature check."""
import argparse
import json
from pathlib import Path
import re
import tomllib
from urllib.parse import quote


def unique_members(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate JSON member in inventory")
    return result


def reject_constant(_token):
    raise ValueError("non-standard JSON constant in inventory")


def identity(row: dict) -> tuple[str, str]:
    if not isinstance(row, dict) or not all(isinstance(row.get(k), str) and row[k].strip()
                                           for k in ("name", "version")):
        raise ValueError("missing package name or version")
    return row["name"], row["version"]


def verify(doc: dict, packages: list[dict]) -> None:
    if not isinstance(doc, dict) or doc.get("bomFormat") != "CycloneDX" or doc.get("specVersion") != "1.5":
        raise ValueError("expected CycloneDX 1.5")
    # The PTSR generator emits revision 1. JSON true and 1.0 also compare equal to 1.
    if type(doc.get("version")) is not int or doc["version"] != 1:
        raise ValueError("expected inventory version 1 (integer)")
    if not packages or not isinstance(doc.get("components"), list):
        raise ValueError("empty lock or missing components")
    expected = {}
    apps = []
    for pkg in packages:
        key = identity(pkg)
        if key in expected:
            raise ValueError(f"duplicate or ambiguous lock entry: {key}")
        checksum = pkg.get("checksum")
        if "checksum" in pkg and not (isinstance(checksum, str) and re.fullmatch(r"[0-9a-f]{64}", checksum)):
            raise ValueError(f"invalid checksum in lock: {key}")
        expected[key] = checksum, pkg.get("source")
        if key[0] == "ptsr-app" and "source" not in pkg:
            apps.append(key[1])
    metadata = doc.get("metadata")
    if not isinstance(metadata, dict) or len(apps) != 1 or identity(metadata.get("component")) != ("ptsr", apps[0]):
        raise ValueError("unexpected application identity")
    if metadata["component"].get("type") != "application":
        raise ValueError("expected application component type in metadata")
    if "externalReferences" in metadata["component"]:
        raise ValueError("unexpected externalReferences on local application")
    for component in doc["components"]:
        name, version = key = identity(component)
        if component.get("type") != "library":
            raise ValueError(f"expected library component type: {key}")
        if key not in expected:
            raise ValueError(f"extra or duplicate component: {key}")
        encoded_name, encoded_version = quote(name, safe=""), quote(version, safe="")
        if component.get("purl") != f"pkg:cargo/{encoded_name}@{encoded_version}":
            raise ValueError(f"unexpected component URL: {key}")
        checksum, source = expected.pop(key)
        if source == "registry+https://github.com/rust-lang/crates.io-index":
            url = f"https://crates.io/crates/{encoded_name}/{encoded_version}"
            if component.get("externalReferences") != [{"type": "distribution", "url": url}]:
                raise ValueError(f"incorrect distribution in externalReferences: {key}")
        elif "externalReferences" in component:
            raise ValueError(f"unexpected externalReferences: {key}")
        hashes = [{"alg": "SHA-256", "content": checksum}] if checksum else []
        if component.get("hashes", []) != hashes:
            raise ValueError(f"component checksum mismatch: {key}")
        choices = component.get("licenses")
        if not isinstance(choices, list) or len(choices) != 1 or not isinstance(choices[0], dict):
            raise ValueError(f"invalid license list: {key}")
        item = choices[0]
        if set(item) == {"license"} and isinstance(item["license"], dict):
            if "id" in item["license"]:
                raise ValueError(f"ambiguous license choice: {key}")
            value = item["license"].get("name")
        elif set(item) == {"expression"}:
            value = item["expression"]
        else:
            raise ValueError(f"invalid license choice: {key}")
        if not isinstance(value, str) or not value.strip():
            raise ValueError(f"empty license: {key}")
        if key == ("ptsr-app", apps[0]) and metadata["component"].get("licenses") != choices:
            raise ValueError("application license differs from local ptsr-app")
    if expected:
        raise ValueError(f"missing components: {len(expected)}")


def check_license_sources(doc: dict, packages: list[dict], root: Path, cargo_home: Path) -> None:
    """Compare a validated inventory to the prepared workspace and locked archives."""
    # Use the adjacent manifest reader even under python -I. Never import code
    # from the directory supplied by --lock, the cache or the current directory.
    import importlib.util

    path = Path(__file__).resolve().with_name("sbom.py")
    spec = importlib.util.spec_from_file_location("ptsr_sbom", path)
    if spec is None or spec.loader is None:
        raise ValueError("missing SBOM manifest reader")
    reader = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(reader)
    reader.application_version(root, packages)
    local = reader.local_licenses(root)
    archives = reader.registry_archives(cargo_home)
    actual = {identity(c): c["licenses"] for c in doc["components"]}
    for pkg in packages:
        name, version = key = identity(pkg)
        if "source" not in pkg:
            declaration = local.get(key)
        elif pkg["source"] == reader.CRATES_IO:
            declaration = reader.registry_license(archives, name, version, pkg.get("checksum"))
        else:
            raise ValueError(f"unsupported license source: {key}")
        expected = reader.license_choice(declaration)
        if "expression" not in expected[0]:
            raise ValueError(f"unresolved source license: {key}")
        if actual[key] != expected:
            raise ValueError(f"license declaration mismatch: {key}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inventory", type=Path)
    parser.add_argument("--lock", type=Path, default=Path("Cargo.lock"))
    parser.add_argument("--require-licenses", action="store_true", help="reject unknown or file-only licenses")
    parser.add_argument("--check-license-sources", type=Path, metavar="CARGO_HOME",
                        help="require resolved licenses and compare every declaration with the prepared "
                             "workspace beside --lock and checksum-verified .crate files in CARGO_HOME")
    args = parser.parse_args()
    try:
        doc = json.loads(args.inventory.read_bytes(), object_pairs_hook=unique_members,
                         parse_constant=reject_constant)
        packages = tomllib.loads(args.lock.read_text(encoding="utf-8"))["package"]
        verify(doc, packages)
        choices = (c["licenses"][0] for c in doc["components"])
        unresolved = sum(
            "license" in choice
            or choice["expression"].lstrip().casefold().startswith("file:")
            or " ".join(choice["expression"].upper().split()) in {"UNKNOWN", "SEE LICENSE FILE"}
            for choice in choices
        )
        if unresolved and (args.require_licenses or args.check_license_sources is not None):
            raise ValueError(f"unresolved license count: {unresolved}")
        if args.check_license_sources is not None:
            check_license_sources(doc, packages, args.lock.parent, args.check_license_sources)
    except (OSError, KeyError, TypeError, ValueError) as exc:
        parser.error(str(exc))
    print(f"Lock inventory matches: {len(packages)} components; unresolved licenses: {unresolved}")
    if args.check_license_sources is not None:
        print(f"Source license declarations match: {len(packages)} components")


if __name__ == "__main__":
    main()
