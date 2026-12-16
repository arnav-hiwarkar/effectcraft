set -uo pipefail
PREV=325f7e32
export CARGO_TERM_COLOR=never
git log --oneline -6
find crates examples -name "*.rs" -exec touch {} + 2>/dev/null; true
echo "=== fmt"
cargo fmt --all -- --check && echo "fmt ok" || echo "FMT FAILED"
echo "=== clippy"
cargo clippy -p effectcraft-engine -p effectcraft-ui-egui --all-targets -- -D warnings 2>&1 | grep -E '^(error|warning: unused)|-->|Finished'; echo "clippy exit ${PIPESTATUS[0]}"
echo "=== green: engine menu_cmds"
cargo nextest run -p effectcraft-engine --no-fail-fast -E 'test(/menu_cmds::/)' 2>&1 | grep -E 'Summary|^\s+FAIL|panicked at|left:|right:' | head -40
NEW='test(/ui_dialog_preview::/)'
echo "=== green: UI dialog preview suite"
cargo nextest run -p effectcraft-ui-egui --no-fail-fast -E "$NEW" 2>&1 | grep -E '^\s+(PASS|FAIL)|Summary|panicked at|left:|right:'
echo "=== green: forms, viewer, dialogs, live preview"
cargo nextest run -p effectcraft-ui-egui --no-fail-fast -E 'test(/forms::/) | test(/panels::viewer/) | test(/ui_viewer::/) | test(/viewer_overlays::/) | test(/preview_merge::/) | test(/ui_dialog/) | test(/live_preview/) | test(/shortcuts::/)' 2>&1 | grep -E 'Summary|^\s+FAIL|panicked at|left:|right:' | head -40
E='{"method":"engine.execute","params":'
snap() {
  cargo run -q -p effectcraft-ui-egui --example snapshot -- --empty --size 1400x900 --scale 1 --settle 3 --out "verify-out/$1" \
    --step "$E"'{"command":"comp.new","params":{"name":"C","width":640,"height":360,"duration":4}}}' \
    --step "$E"'{"command":"layer.newSolid","params":{"name":"Plate","color":"#406080","width":640,"height":360}}}' \
    --step "$E"'{"command":"mask.new","params":{"layer":"Plate","vertices":[[80,60],[300,40],[520,140],[400,300],[120,240]],"outTangents":[[60,-20],[0,0],[0,50],[-40,20],[0,0]],"closed":true}}}' \
    --step "$E"'{"command":"layer.select","params":{"layers":["Plate"]}}}' \
    --step '{"method":"ui.menu.invoke","params":{"id":"layer.mask.shape","params":{}}}' \
    --step '{"method":"ui.drag","params":{"from":{"id":"form.field.bounds[2]","fx":0.1},"to":{"id":"form.field.bounds[2]","fx":0.95},"steps":12}}' \
    --step '{"method":"ui.drag","params":{"from":{"id":"form.field.bounds[3]","fx":0.1},"to":{"id":"form.field.bounds[3]","fx":0.6},"steps":12}}' || echo "snapshot $1 failed"
}
snap 4913-after.png
echo "=== red: UI product files from $PREV, tests kept (engine stays at HEAD)"
git checkout $PREV -- crates/ui-egui/src/panels/forms.rs crates/ui-egui/src/panels/live_preview.rs crates/ui-egui/src/panels/viewer.rs crates/ui-egui/src/panels/viewer_overlays.rs crates/ui-egui/src/app/frame.rs
sed -i 's/let shown = effectcraft_ui_egui::panels::forms::previewed(h.state())?;/let shown: \&std::sync::Arc<effectcraft_engine::project::Project> = None?;/' crates/ui-egui/tests/it/ui_dialog_preview.rs
git status --short
find crates -name "*.rs" -exec touch {} +
git diff -- crates/ui-egui/tests | head -20
cargo nextest run -p effectcraft-ui-egui --no-fail-fast -E "$NEW" 2>&1 | grep -E '^\s+(PASS|FAIL)|Summary|panicked at|left:|right:|^error'
snap 4913-before.png
ls -la verify-out
exit 0
