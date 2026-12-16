set -uo pipefail
DC=crates/render/src/disk_cache.rs
git log --oneline -2
echo "== fmt"; cargo fmt --all -- --check; echo "fmt exit $?"
echo "== clippy"; cargo clippy -p effectcraft-render -p effectcraft-engine --all-targets -- -D warnings 2>&1 | grep -E "^(warning: [^p]|error)|-->|Finished" | head -20; echo "clippy exit ${PIPESTATUS[0]}"
echo "== green"
cargo nextest run -p effectcraft-render -p effectcraft-engine --no-fail-fast -E 'test(/disk_cache/) | test(/storage/) | test(/purge/)' 2>&1 | grep -E "FAIL|Summary|panicked|assertion|left:|right:" | head -20; echo "green exit ${PIPESTATUS[0]}"
echo "== red: product code from 65869c34, new tests kept"
python3 - <<'PY'
import subprocess
new=open("crates/render/src/disk_cache.rs").read()
old=subprocess.check_output(["git","show","65869c34:crates/render/src/disk_cache.rs"],text=True)
marker="#[cfg(test)]\nmod tests {"
assert new.count(marker)==1 and old.count(marker)==1
open("crates/render/src/disk_cache.rs","w").write(old.split(marker)[0]+marker+new.split(marker)[1])
PY
cargo nextest run -p effectcraft-render --no-fail-fast -E 'test(a_purge_in_a_folder_it_cannot_list_deletes_what_it_moved_and_says_so) | test(a_purge_lists_each_folder_once)' 2>&1 | grep -E "panicked|assertion|left:|right:|FAIL|PASS" | head -10; echo "red exit ${PIPESTATUS[0]} (expected non-zero)"
git checkout HEAD -- $DC
