set -uo pipefail
PREV=c8e631e2
C1=24b4b6e1
UI='test(/ui_purge_confirm::/) | test(/ui_settings_info::/) | test(/ui_settings_keyboard::/) | test(/ui_project_delete::/) | test(/delete_items::/) | test(/panels::forms::/) | test(/menus::shortcuts/) | test(/ui_accessibility/) | test(/ui_web_gpu_storage::settings_disk_page/) | test(/ui_about_resize::/)'
git log --oneline -4
echo "== fmt"; cargo fmt --all -- --check; echo "fmt exit $?"
echo "== clippy"; cargo clippy -p effectcraft-ui-egui --all-targets -- -D warnings 2>&1 | grep -E "^(warning: [^p]|error)|-->|Finished" | head -40; echo "clippy exit ${PIPESTATUS[0]}"
echo "== green"
cargo nextest run -p effectcraft-ui-egui --no-fail-fast -E "$UI" 2>&1 | grep -E "PASS.*purge|FAIL|Summary|panicked|left:|right:" | head -40; echo "green exit ${PIPESTATUS[0]}"
echo "== new purge tests 5 times"
fails=0; for i in 1 2 3 4 5; do cargo nextest run -p effectcraft-ui-egui --no-fail-fast -E 'test(/ui_purge_confirm::/)' >/tmp/rep.txt 2>&1 || { fails=$((fails+1)); grep -E "FAIL|panicked" /tmp/rep.txt | head -5; }; done
grep -E "Summary" /tmp/rep.txt; echo "repeat fails=$fails/5"
echo "== red A: product files from $PREV, tests of HEAD"
git checkout $PREV -- crates/ui-egui/src/panels/purge_confirm.rs crates/ui-egui/src/panels/forms.rs crates/ui-egui/src/menus/shortcuts.rs
git status --short
cargo nextest run -p effectcraft-ui-egui --no-fail-fast -E 'test(/ui_purge_confirm::/)' 2>&1 | grep -E "PASS|FAIL|panicked|left:|right:|Summary" | head -30; echo "red A exit ${PIPESTATUS[0]} (expected non-zero)"
echo "== red B: product file from $C1 (origin fix only), tests of HEAD"
git checkout $C1 -- crates/ui-egui/src/panels/purge_confirm.rs crates/ui-egui/src/panels/forms.rs crates/ui-egui/src/menus/shortcuts.rs
git status --short
cargo nextest run -p effectcraft-ui-egui --no-fail-fast -E 'test(/ui_purge_confirm::/)' 2>&1 | grep -E "PASS|FAIL|panicked|left:|right:|Summary" | head -30; echo "red B exit ${PIPESTATUS[0]} (expected non-zero)"
git checkout HEAD -- crates
touch crates/ui-egui/src/panels/purge_confirm.rs crates/ui-egui/src/panels/forms.rs crates/ui-egui/src/menus/shortcuts.rs
echo "== with #4911 (fix/purge-no-freeze) merged"
git fetch -q --depth=60 https://github.com/arnav-hiwarkar/effectcraft fix/purge-no-freeze
git -c user.name=v -c user.email=v@v merge -q --no-edit FETCH_HEAD; echo "merge exit $?"
git log --oneline -3
cargo clippy -p effectcraft-ui-egui --all-targets -- -D warnings 2>&1 | grep -E "^(warning: [^p]|error)|-->|Finished" | head -20; echo "merged clippy exit ${PIPESTATUS[0]}"
cargo nextest run -p effectcraft-ui-egui --no-fail-fast -E 'test(/ui_purge_confirm::/) | test(/ui_settings_info::/)' 2>&1 | grep -E "PASS.*purge|FAIL|Summary|panicked|left:|right:" | head -20; echo "merged ui exit ${PIPESTATUS[0]}"
cargo nextest run -p effectcraft-engine --no-fail-fast -E 'test(/purge/) | test(/storage/)' 2>&1 | grep -E "FAIL|Summary|panicked" | head -20; echo "merged engine exit ${PIPESTATUS[0]}"
