set -uo pipefail
cargo fmt --all --check; echo "FMT $?"
cargo nextest run --no-fail-fast -p effectcraft-ui-egui -E 'test(/frames::|render_time|refilling|retiring_the_gpu|ui_viewer|ui_gpu|live_edit|multiview|ui_info|crypto|pane/)'; echo "GREEN $?"
python3 - <<'P'
f='crates/ui-egui/src/app/gpu.rs'; s=open(f).read(); a="            self.viewer_shown_render_time = self.viewer_tex.as_ref().and_then(ViewerTexture::shown_render_time);\n"; assert s.count(a)==1; open(f,"w").write(s.replace(a,"            let _ = ViewerTexture::shown_render_time;\n"))
P
cargo nextest run -p effectcraft-ui-egui -E 'test(retiring_the_gpu_restores)'; echo "RED(expect nonzero) $?"
