Backup of work that existed on one machine only, 2026-12-26. Unbuilt, unmeasured, not for merging.

- craft-libs/*.bundle: exact commits. In a craft-libs clone that has a754ce614e68eaa6f767c8ede383085666f89264: `git fetch <name>.bundle HEAD:<branch>`. Heads are in craft-libs/HEADS.txt; `hint` has the same head as `lab`.
- craft-libs/lab-uncommitted.diff: uncommitted edits; `git apply` on top of `lab`.
- effectcraft/*.patch: commits that were on no remote; `git am` on the parent listed in effectcraft/HEADS.txt.
