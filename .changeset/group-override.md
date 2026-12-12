---
default: patch
---

# Apply overrides using the workspace’s pnpm version

Match dependency-group overrides against the group declared in the manifest on pnpm 12.17 and later. Use strict workspace and override range parsing from pnpm 12.22. When selectors overlap, follow pnpm’s subset precedence from 11.28.13 on the 11.x line and 12.22 on the 12.x line.
