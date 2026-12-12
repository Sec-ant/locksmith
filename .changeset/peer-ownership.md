---
default: patch
---

# Preserve compatible peer providers across workspaces

When a mix of baseline and installed pins cannot satisfy a peer cycle, recover a consistent installed assignment and keep independent baseline pins. Check ownership only for disputed snapshots and reuse verified provider graphs until a relevant dependency or alias changes.

Match pnpm 12 peer checks for prereleases of 0.x versions and combined comparators, including the wildcard bounds introduced in 12.28.
