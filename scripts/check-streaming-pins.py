#!/usr/bin/env python3
"""Check the committed streaming interface graph without Cargo source overrides."""

import argparse
import copy
from pathlib import Path
import sys
import tomllib

ROOT = Path(__file__).resolve().parent.parent
MANIFESTS = (
    "Cargo.toml",
    "fuzz/Cargo.toml",
    "zencodecs/fuzz/Cargo.toml",
    "demo/crate/Cargo.toml",
    "wasm-size-shim/Cargo.toml",
    "tools/metadata-services/Cargo.toml",
)
INTERFACE_PACKAGES = ("zencodec", "zencodec-io", "zencodec-testkit", "zenmeta")
URL = "https://github.com/imazen/zencodec"
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"


def check_graph(manifest, lock, expected):
    """Validate one manifest + lockfile against expected source.

    `expected` is either a 40-char git revision (git-patch mode) or `None`
    (crates.io registry mode, where no manifest patches any interface package).
    """
    errors = []
    patches = manifest.get("patch", {}).get("crates-io", {})
    if expected is None:
        for name in INTERFACE_PACKAGES:
            if name in patches:
                errors.append(f"{name} must not be patched when zencodec resolves from registry")
    else:
        pin = patches.get("zencodec", {})
        if pin.get("git") != URL or pin.get("rev") != expected or "path" in pin:
            errors.append("zencodec patch must use the production git revision")
        for name in INTERFACE_PACKAGES:
            companion = patches.get(name)
            if companion is not None and (
                companion.get("git") != URL or companion.get("rev") != expected or "path" in companion
            ):
                errors.append(f"{name} patch differs from production")
    for name in INTERFACE_PACKAGES:
        packages = [p for p in lock["package"] if p["name"] == name]
        if name == "zencodec" and len(packages) != 1:
            errors.append("lock must contain exactly one zencodec package")
        if len(packages) > 1:
            errors.append(f"lock contains duplicate {name} packages")
        for package in packages:
            source = package.get("source", "")
            if expected is None:
                if source != REGISTRY:
                    errors.append(f"{name} lock source differs from crates.io registry")
            elif not source.startswith(f"git+{URL}?") or not source.endswith(f"#{expected}"):
                errors.append(f"{name} lock source differs from production")
    return errors


def self_test():
    # Git-patch mode negative controls
    rev = "1" * 40
    manifest = {"patch": {"crates-io": {"zencodec": {"git": URL, "rev": rev}}}}
    lock = {"package": [{"name": "zencodec", "source": f"git+{URL}?rev={rev}#{rev}"}]}
    assert not check_graph(manifest, lock, rev)
    bad = copy.deepcopy(manifest)
    bad["patch"]["crates-io"]["zencodec"] = {"path": "../../zencodec"}
    assert check_graph(bad, lock, rev)
    bad = copy.deepcopy(manifest)
    bad["patch"]["crates-io"]["zencodec"]["rev"] = "2" * 40
    assert check_graph(bad, lock, rev)
    for source in (None, REGISTRY, f"git+{URL}?rev=old#old"):
        bad = copy.deepcopy(lock)
        if source is None:
            del bad["package"][0]["source"]
        else:
            bad["package"][0]["source"] = source
        assert check_graph(manifest, bad, rev)
    bad = copy.deepcopy(lock)
    bad["package"].append(copy.deepcopy(bad["package"][0]))
    assert check_graph(manifest, bad, rev)
    for name in INTERFACE_PACKAGES[1:]:
        stale = copy.deepcopy(manifest)
        stale["patch"]["crates-io"][name] = {"git": URL, "rev": "2" * 40}
        assert check_graph(stale, lock, rev)
        bad = copy.deepcopy(lock)
        bad["package"].append({"name": name, "source": f"git+{URL}?rev=old#old"})
        assert check_graph(manifest, bad, rev)

    # Crates.io registry mode negative controls
    reg_manifest = {"patch": {"crates-io": {}}}
    reg_lock = {"package": [{"name": "zencodec", "source": REGISTRY}]}
    assert not check_graph(reg_manifest, reg_lock, None)
    for name in INTERFACE_PACKAGES:
        bad = copy.deepcopy(reg_manifest)
        bad["patch"]["crates-io"][name] = {"git": URL, "rev": rev}
        assert check_graph(bad, reg_lock, None)
    for source in (None, f"git+{URL}?rev={rev}#{rev}"):
        bad = copy.deepcopy(reg_lock)
        if source is None:
            del bad["package"][0]["source"]
        else:
            bad["package"][0]["source"] = source
        assert check_graph(reg_manifest, bad, None)
    bad = copy.deepcopy(reg_lock)
    bad["package"].append({"name": "zencodec", "source": f"git+{URL}?rev={rev}#{rev}"})
    assert check_graph(reg_manifest, bad, None)
    print("streaming pin negative controls pass")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    if parser.parse_args().self_test:
        self_test()
        return 0
    production = tomllib.loads((ROOT / MANIFESTS[0]).read_text())
    prod_pin = production.get("patch", {}).get("crates-io", {}).get("zencodec")
    if prod_pin is None:
        expected = None
    else:
        expected = prod_pin["rev"]
        if len(expected) != 40 or any(c not in "0123456789abcdef" for c in expected):
            raise ValueError("production zencodec revision must be a full commit hash")
    failures = []
    for relative in MANIFESTS:
        path = ROOT / relative
        manifest = tomllib.loads(path.read_text())
        lock = tomllib.loads(path.with_name("Cargo.lock").read_text())
        errors = check_graph(manifest, lock, expected)
        for table in manifest.get("patch", {}).values():
            for name, patch in table.items():
                if "path" in patch and not (path.parent / patch["path"]).resolve().is_relative_to(ROOT):
                    errors.append(f"external sibling patch: {name}")
        failures.extend(f"{relative}: {error}" for error in errors)
        if not errors:
            desc = "crates.io registry" if expected is None else expected
            print(f"{relative}: one zencodec at {desc}")
    for failure in failures:
        print(failure, file=sys.stderr)
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
