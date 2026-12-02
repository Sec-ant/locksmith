---
default: minor
---

Add `--context FILE` to `repair` (and `RepairInput::apply_effective` / Node `effectiveManifests`) to supply effective manifests after pnpmfile hooks, with an explicit rootless mode for workspaces without a root manifest. Node callers can also mark registry manifests processed by the target workspace with `effectiveRegistryManifests`.
