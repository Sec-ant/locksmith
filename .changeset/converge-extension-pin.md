---
default: patch
---

Verify an out-of-range package-extension pin against the published dependency declaration before using it during convergence. Respect a published range that takes precedence over a link extension. Honor overlapping and removed overrides, and compare relative workspace links by their targets. Check the selected target of a dependency supplied as a peer. Retain a locked release when its published or overridden npm alias tag stays the same, and verify new selections against the registry.
