---
default: patch
---

Check the pnpmfile checksum recorded in each source lock before reusing its package graph in a contextual merge or repair. Carry the verified checksum into the merged lock.
