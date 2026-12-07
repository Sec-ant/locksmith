---
default: patch
---

Speed up convergence on large workspaces by limiting dependency and peer updates to affected projects. Preserve unrelated pins, adopt compatible local workspace packages for range edits, and reconnect consumers when a provider's publish directory changes. Handle adding or removing the root importer.
