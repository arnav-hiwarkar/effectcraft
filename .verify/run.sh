set -uo pipefail
BASE=40a9e70b
status=0
step() { echo "=== $*"; }
git log --oneline -4
git ls-files -z crates | xargs -0 touch
cat > /tmp/b3.jsonl <<'J'
{"method":"engine.execute","params":{"command":"comp.new","params":{"name":"Menus","width":640,"height":360,"duration":2}}}
{"method":"engine.execute","params":{"command":"layer.newText","params":{"text":"Animate me","size":60,"position":[120,200]}}}
{"method":"engine.execute","params":{"command":"window.panel","params":{"panel":"properties"}}}
{"method":"ui.click","params":{"id":"properties.addAnimator"}}
{"method":"ui.move","params":{"x":1150,"y":338}}
{"method":"ui.move","params":{"x":1161,"y":338}}
J
shoot() { cargo run -q -p effectcraft-ui-egui --example snapshot -- --empty --size 1400x900 --scale 2 --script /tmp/b3.jsonl --out "verify-out/$1.png" 2>&1 | grep -v '"method"' | grep -E "error|panicked|snapshot" | tail -5; }
F='test(/text_animator_menus|text_animate_menu_adds|per_character_3d_entry/)'
nt() { cargo nextest run --no-fail-fast "$@" 2>&1 | grep -E "^\s+(PASS|FAIL|SIGSEGV|TIMEOUT) |Summary|panicked|focus is on|left:|right:|^error" ; }
step fmt; cargo fmt --check -p effectcraft-engine -p effectcraft-ui-egui -p effectcraft-project || status=1
step clippy; cargo clippy -q -p effectcraft-project -p effectcraft-engine -p effectcraft-ui-egui --all-targets -- -D warnings 2>&1 | grep -E "^(error|warning)" -A8 | grep -v "repository" | head -40
step green; nt -p effectcraft-engine -p effectcraft-ui-egui -E "$F"
step menus-and-i18n; nt -p effectcraft-engine -p effectcraft-ui-egui -E 'test(/menus::|i18n|ui_timeline_shapes|ui_menus|ui_accessibility_audit/)' | grep -E "FAIL|Summary|panicked"
step after-shot; shoot B3-after
step red; git checkout -q $BASE -- crates/project/src crates/engine/src/menus.rs crates/ui-egui/src; git status --short
nt -p effectcraft-ui-egui -E 'test(/text_animator_menus_group|text_animate_menu_adds/)'
step before-shot; shoot B3-before
git checkout -q -f HEAD -- .
exit $status
