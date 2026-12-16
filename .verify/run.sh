set -uo pipefail
cargo fmt --all --check; echo "FMT $?"
cargo nextest run --no-fail-fast -p effectcraft-ui-egui -E 'test(/viewer|mask|pen|tangent/)'; echo "GREEN $?"
cargo clippy -p effectcraft-ui-egui --all-targets -- -D warnings; echo "CLIPPY $?"
python3 - <<'P'
f='crates/ui-egui/src/panels/viewer.rs'; s=open(f).read()
i=s.index("fn pull_tangents"); j=s.index("fn phase_dragstart")
b=s[i:j].replace("h.l2c.inverse()?","h.l2c.inverse().unwrap_or(Mat3::IDENTITY)"); open(f,'w').write(s[:i]+b+s[j:])
P
git diff --stat
cargo nextest run -p effectcraft-ui-egui -E 'test(a_point_of_a_layer_scaled_to_nothing)'; echo "RED(expect nonzero) $?"
