set -uo pipefail
cargo fmt --all --check; echo "FMT $?"
cargo nextest run --no-fail-fast -p effectcraft-ui-egui --lib --test it -E 'test(/typed|scrub|pointer_wrap|inline_edit|undo_step/)'; echo "GREEN $?"
cargo clippy -p effectcraft-ui-egui --all-targets -- -D warnings; echo "CLIPPY $?"
perl -0pi -e 's/(\*p \+= state\.offset;\n        \}\n        )false/$1committed/' crates/ui-egui/src/pointer_wrap.rs
git diff --stat
cargo nextest run -p effectcraft-ui-egui --test it -E 'test(committing_a_typed_value_during)'; echo "RED(expect nonzero) $?"
