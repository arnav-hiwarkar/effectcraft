set -euo pipefail
export CARGO_TERM_COLOR=never
git log --oneline -6
cargo fmt --all --check
cargo clippy -p effectcraft-engine -p effectcraft-ui-egui --all-targets -- -D warnings
OUT=verify-out
cat > /tmp/steps.jsonl <<'EOF'
{"method":"engine.execute","params":{"command":"comp.new","params":{"name":"Masks","width":640,"height":360,"duration":4}}}
{"method":"engine.execute","params":{"command":"layer.newSolid","params":{"name":"Plate","color":"#d06030","width":640,"height":360}}}
{"method":"engine.execute","params":{"command":"mask.new","params":{"layer":"Plate","vertices":[[220,90],[330,60],[430,140],[380,250],[250,230]],"outTangents":[[40,-20],[0,0],[0,40],[-40,20],[0,0]],"closed":true}}}
{"method":"engine.execute","params":{"command":"layer.select","params":{"layers":["Plate"]}}}
{"method":"engine.execute","params":{"command":"layer.mask.bounds","params":{"layer":"Plate","mask":1}}}
{"method":"ui.menu.invoke","params":{"id":"layer.mask.shape"}}
{"method":"snap","params":{"path":"verify-out/f1-1-open.png"}}
{"method":"ui.type","params":{"text":"40"}}
{"method":"ui.key","params":{"key":"Tab"}}
{"method":"ui.type","params":{"text":"60"}}
{"method":"ui.key","params":{"key":"Tab"}}
{"method":"ui.type","params":{"text":"600"}}
{"method":"ui.key","params":{"key":"Tab"}}
{"method":"ui.type","params":{"text":"330"}}
{"method":"ui.key","params":{"key":"Tab"}}
{"method":"snap","params":{"path":"verify-out/f1-2-preview.png"}}
{"method":"ui.inspect","params":{}}
{"method":"ui.elements","params":{"prefix":"form."}}
EOF
cargo run -q -p effectcraft-ui-egui --example snapshot -- --empty --size 1400x900 --scale 1 --script /tmp/steps.jsonl --out "$OUT/f1-final.png" > "$OUT/replies.txt" 2>&1
cargo nextest run -p effectcraft-engine -p effectcraft-ui-egui --no-fail-fast -E 'package(=effectcraft-engine) & kind(lib) | test(/ui_dialog_preview::|forms::|panels::viewer|ui_viewer::|viewer_overlays::|preview_merge::|live_preview|mask_reveal|command_gate::/)'
