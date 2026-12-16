set -uo pipefail
O=verify-out
mkdir -p $O
export CARGO_TERM_COLOR=never
step() {
  local name=$1; shift
  local t=$(date +%s)
  "$@" > "$O/$name.log" 2>&1
  local rc=$?
  echo "$name rc=$rc $(( $(date +%s) - t ))s" | tee -a $O/summary.txt
  grep -E "^\s+(PASS|FAIL|SIGSEGV|TIMEOUT)|^\s+Summary|^error|^test result|panicked|assertion" "$O/$name.log" | grep -v " PASS " | tail -n 40
  return 0
}
on() { git fetch -q --depth=20 origin "$1" && git checkout -q -f FETCH_HEAD && git log --oneline -1 | tee -a $O/summary.txt; }
red() { local base=$1; shift; git checkout -q "$base" -- "$@" && git status --short | tee -a $O/summary.txt; }
back() { git checkout -q HEAD -- . ; }

on feat/comp-header-menu
step d5-clippy cargo clippy -p effectcraft-engine -p effectcraft-ui-egui --all-targets -- -D warnings
step d5-ui cargo nextest run -p effectcraft-ui-egui --test it --no-fail-fast -E 'test(/ui_viewers::|ui_comp_/)'
red 033faf52 crates/ui-egui/src/panels/viewer.rs crates/ui-egui/src/panels.rs; step d5-red cargo nextest run -p effectcraft-ui-egui --test it --no-fail-fast -E 'test(/copy_frame_from_a_viewer/)'; back

on fix/frame-render-time
step d6-clippy cargo clippy -p effectcraft-engine -p effectcraft-ui-egui --all-targets -- -D warnings
step d6-ui cargo nextest run -p effectcraft-ui-egui --test it --no-fail-fast -E 'test(/ui_frame_render_time::|ui_viewer::|ui_info/)'
step d6-lib cargo nextest run -p effectcraft-ui-egui --lib --no-fail-fast -E 'test(/frames::|control::/)'
red cf317ae5 crates/ui-egui/src/app.rs crates/ui-egui/src/app/viewer_frames.rs crates/ui-egui/src/lib.rs crates/ui-egui/src/panels/viewer.rs crates/ui-egui/src/panels/viewer/view.rs
step d6-red cargo nextest run -p effectcraft-ui-egui --test it --no-fail-fast -E 'test(/ui_frame_render_time::/)'; back
