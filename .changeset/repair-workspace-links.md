---
default: patch
---

Keep a valid workspace link during `repair` and contextual `merge` even if another directory offers a higher matching version, and reselect links that fail the runner's range check. Preserve injected directories and their deduplicated links only when the recorded target matches the final workspace declaration.
