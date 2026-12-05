---
default: patch
---

Verify an out-of-range package-extension pin against the published dependency declaration before using it during convergence. Respect a published range that takes precedence over a link extension. Account for baseline overrides and verify a published npm alias tag against its registry selection.
