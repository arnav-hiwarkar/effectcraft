set -uo pipefail
cargo nextest run -p effectcraft-ui-egui -E 'test(/layer_style/)'; echo "GREEN $?"
git fetch -q --depth 50 origin verify/lead-c1 || true
base=$(git log --format=%H -n 3 | sed -n 3p)
git show "$base:crates/ui-egui/src/panels/layer_styles_dialog.rs" > crates/ui-egui/src/panels/layer_styles_dialog.rs; touch crates/ui-egui/src/panels/layer_styles_dialog.rs
grep -c global_light_value crates/ui-egui/src/panels/layer_styles_dialog.rs
cargo nextest run -p effectcraft-ui-egui -E 'test(layer_style_angle)'; echo "RED(expect nonzero) $?"
