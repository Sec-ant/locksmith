---
default: patch
---

Require a matching locked peer binding before `converge` replaces a retained package's registry peer with an aliased local directory. When a retained consumer gains or loses a peer, its nested snapshot references preserve the selected ordinary dependencies and identify the actual bound instances of locally supplied peers. Convergence also accepts equivalent short and fully qualified references when two roots share a snapshot.
