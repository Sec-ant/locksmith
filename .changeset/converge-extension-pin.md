---
default: patch
---

Verify an out-of-range package-extension pin against the published dependency declaration before using it during convergence. Respect a published range that takes precedence over a link extension. Honor overlapping overrides and verify the local target of a dependency supplied as a peer. Retain an unchanged published npm alias tag and its locked release, and verify new selections against the registry.
