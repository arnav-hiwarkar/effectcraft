set -uo pipefail
cargo fmt --all --check; echo "FMT $?"
cargo nextest run --no-fail-fast -p effectcraft-ui-egui -E 'test(/frames::|render_time|refilling|ui_viewer|live_edit|multiview|ui_info|crypto/)'; echo "GREEN $?"
cargo clippy -p effectcraft-ui-egui --all-targets -- -D warnings; echo "CLIPPY $?"
python3 - <<'P'
f='crates/ui-egui/src/panels/viewer/frame.rs'; s=open(f).read(); a="    app.viewer_shown_render_time = frame.render_time.map(|took| (key, took));\n"; assert s.count(a)==1; open(f,'w').write(s.replace(a,""))
f='crates/ui-egui/src/panels/viewer.rs'; s=open(f).read(); a="        let k = frame.key;\n"; assert s.count(a)==1; open(f,'w').write(s.replace(a,a+"        app.viewer_shown_render_time = frame.render_time.map(|took| (k, took));\n"))
P
cargo nextest run -p effectcraft-ui-egui -E 'test(refilling_the_cache)'; echo "RED(expect nonzero) $?"
