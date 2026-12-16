set -uo pipefail
cargo fmt --all --check; echo "FMT $?"
T='test(a_hot_number_disabled_while_typing) + test(/layer_style|ui_inline_edit|hot_number/)'
cargo nextest run --no-fail-fast -p effectcraft-ui-egui -E "$T"; echo "GREEN $?"
cargo clippy -p effectcraft-render -p effectcraft-ui-egui --all-targets -- -D warnings; echo "CLIPPY $?"
python3 - <<'P'
f='crates/ui-egui/src/widgets.rs'; s=open(f).read(); a="if ui.is_enabled()\n                && !ui.input"; assert s.count(a)==1; open(f,'w').write(s.replace(a,"if !ui.input"))
P
cargo nextest run -p effectcraft-ui-egui -E 'test(a_hot_number_disabled_while_typing)'; echo "RED(expect nonzero) $?"
