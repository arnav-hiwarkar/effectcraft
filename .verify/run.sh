set -euo pipefail
export CARGO_TERM_COLOR=never
git log --oneline -6
cargo fmt --all --check
packages=(-p effectcraft-render -p effectcraft-engine -p effectcraft-script)
cargo clippy "${packages[@]}" --all-targets -- -D warnings
cargo nextest run "${packages[@]}" --no-fail-fast -E 'test(/disk_cache|storage|purge|tests::panels::|project_switch_does_not_join|background_task|job_cancel/)'
echo "Regression checks with the old task handling and the new tests"
git restore --source=5c8067ed -- crates/engine/src/background/jobs.rs crates/engine/src/session/edit.rs crates/engine/src/cmd/edit.rs
python3 - <<'PY'
from pathlib import Path
p=Path("crates/engine/src/tests/disk_cache.rs")
s=p.read_text()
i=s.rindex('#[cfg(',0,s.index('fn project_switch_does_not_join_a_running_cache_cleanup_or_disable_cancel'))
p.write_text(s[:i]+s[s.index('fn toasts(',i):])
PY
set +e
cargo nextest run -p effectcraft-engine -p effectcraft-script --no-fail-fast -E 'test(/switching_projects_preserves_the_disk_purge|a_purge_that_leaves_files_shows_one_toast|app_purge_throws_instead/)' 2>&1 | tee verify-out/red.log
rc=${PIPESTATUS[0]}
set -e
test "$rc" -ne 0
for name in switching_projects_preserves_the_disk_purge a_purge_that_leaves_files_shows_one_toast app_purge_throws_instead; do
  grep -E "FAIL .*($name)" verify-out/red.log
done
