---
default: patch
---

Speed up workspace validation, convergence, and revision repair by avoiding unnecessary directory traversal, reading and parsing manifests in parallel, and batching committed manifest reads through Git with bounded memory use. Git-backed commands now require Git 2.38 or later, matching the existing merge-driver requirement.
