set -uo pipefail
cargo fmt --all --check; echo "FMT $?"
cargo nextest run --no-fail-fast -p effectcraft-engine -E 'test(/clear|cut|copy|paste|delete|mask|puppet/)'; echo "GREEN $?"
cargo clippy -p effectcraft-engine --all-targets -- -D warnings; echo "CLIPPY $?"
git show HEAD:crates/engine/src/cmd/edit.rs > /dev/null
git fetch -q --depth 50 origin verify/lead-cut || true
base=$(git log --format=%H -n 3 | sed -n 3p)
git show "$base:crates/engine/src/cmd/edit.rs" > crates/engine/src/cmd/edit.rs; touch crates/engine/src/cmd/edit.rs
grep -c loose_vertices_selected crates/engine/src/cmd/edit.rs
cargo nextest run -p effectcraft-engine -E 'test(cut_with_only_points)'; echo "RED(expect nonzero) $?"
