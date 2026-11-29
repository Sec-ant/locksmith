---
default: minor
---

Add a global `--workspace-root <DIR>` flag so `validate --workspace`, `repair`, and `converge` support cross-directory workspace layouts (such as Rush subspaces without a sibling root `package.json`) while keeping parent-directory traversal bounded to the declared root.
