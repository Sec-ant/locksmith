"""Controlled v9 graph workloads: shared peer choices and deep, disjoint releases."""
import json
from pathlib import Path
import sys


def write_yaml(path, doc):
    # Block mappings exercise the same parser as pnpm's ordinary lockfile.
    def lines(value, indent=0):
        for key, val in value.items():
            prefix = " " * indent + json.dumps(key) + ":"
            if isinstance(val, dict) and val:
                yield prefix
                yield from lines(val, indent + 2)
            else:
                yield prefix + " " + json.dumps(val, separators=(",", ":"))

    path.write_text("\n".join(lines(doc)) + "\n")


def graph():
    return {"lockfileVersion": "9.0", "importers": {}, "packages": {}, "snapshots": {}}


def package(doc, name, version="1.0.0", **fields):
    doc["packages"][f"{name}@{version}"] = {"resolution": {"integrity": "sha512-dGVzdA=="}, **fields}


def snapshot(doc, name, reference="1.0.0", dependencies=None):
    doc["snapshots"][f"{name}@{reference}"] = {"dependencies": dependencies} if dependencies else {}


def chain(doc, name, length):
    for index in range(length):
        current = f"{name}-{index}"
        package(doc, current)
        snapshot(doc, current, dependencies={f"{name}-{index+1}": "1.0.0"} if index + 1 < length else None)


def importer(dependencies):
    return {"dependencies": {name: {"specifier": "1.0.0", "version": reference} for name, reference in dependencies.items()}}


def ownership(directory, width, depth, branches, participants, disputes=1):
    directory.mkdir()
    overrides = {"unrelated>unused": "1.0.0"}
    for filename, host, header in [("base", "1.0.0", {}), ("theirs", "2.0.0", overrides)]:
        doc = graph()
        doc["settings"] = {"autoInstallPeers": True, "excludeLinksFromLockfile": False}
        doc["overrides"] = header
        for name, version in [("host", "1.0.0"), ("host", host), ("leaf", host)]:
            package(doc, name, version)
            snapshot(doc, name, version)
        provider = f"1.0.0(host@{host})"
        for index in range(disputes):
            plugin = "plugin" if index == 0 else f"plugin-{index}"
            partner = "partner" if index == 0 else f"partner-{index}"
            package(doc, plugin, peerDependencies={partner: "*"})
            package(doc, partner, peerDependencies={"host": "*"})
            snapshot(doc, plugin, f"1.0.0({partner}@1.0.0)", {partner: provider})
            snapshot(doc, partner, provider, {"host": host, "leaf": host})
        for branch in range(branches):
            chain(doc, f"common-{branch}", depth)
        for index in range(width):
            dependencies = {"host": "1.0.0", f"common-{index % branches}-0": "1.0.0"}
            if index < participants:
                for dispute in range(disputes):
                    # Mixed owner sets ranging from ubiquitous to a fraction of roots.
                    if dispute % 5 == 0 or (index + dispute) % 5 == 0:
                        plugin = "plugin" if dispute == 0 else f"plugin-{dispute}"
                        partner = "partner" if dispute == 0 else f"partner-{dispute}"
                        dependencies[plugin] = f"1.0.0({partner}@1.0.0)"
            doc["importers"]["." if index == 0 else f"apps/site-{index:04d}"] = importer(dependencies)
        write_yaml(directory / f"{filename}.yaml", doc)
    # The other source has an unrelated parent override; the preferred peer
    # witness remains host 1, even when assembly initially selects its source.
    manifests = {key: {"dependencies": {name: record["specifier"] for name, record in body["dependencies"].items()}} for key, body in doc["importers"].items()}
    config = {"overrides": overrides}
    (directory / "context.json").write_text(json.dumps({
        "target": "ours", "manifests": manifests, "configurations": [config] * 3,
        "configuration": config, "patches": {},
    }))


def inspection(path):
    doc = graph()
    # 32 distinct deep dependency trees, 16 workspace roots per tree.
    # Most releases have a single instance and no peer finding.
    for branch in range(32):
        chain(doc, f"dep-{branch}", 128)
    package(doc, "plugin", peerDependencies={"host": "^1.0.0"})
    for context in range(16):
        host = f"{context + 1}.0.0"
        package(doc, "host", host)
        snapshot(doc, "host", host)
        snapshot(doc, "plugin", f"1.0.0(host@{host})", {"host": host})
    for index in range(512):
        host = f"{index % 16 + 1}.0.0"
        record = importer({
            f"dep-{index % 32}-0": "1.0.0", "host": host,
            "plugin": f"1.0.0(host@{host})",
        })
        record["dependencies"]["host"]["specifier"] = host
        doc["importers"][f"apps/site-{index:04d}"] = record
    doc["importers"]["."] = {}
    write_yaml(path, doc)


if __name__ == "__main__":
    root = Path(sys.argv[1])
    ownership(root / "peer-shared", 512, 384, 1, 512)
    ownership(root / "peer-disjoint", 256, 32, 256, 1)
    ownership(root / "peer-many", 408, 768, 10, 408, 128)
    inspection(root / "inspect-deep.yaml")
