set -uo pipefail
git log --oneline -9
cargo fmt --all --check && echo "fmt ok"
cargo clippy -p effectcraft-text -p effectcraft-render -p effectcraft-ui-egui --all-targets -- -D warnings && echo "clippy ok"
cargo nextest run -p effectcraft-text -p effectcraft-render -p effectcraft-ui-egui -E 'package(effectcraft-text) | (package(effectcraft-render) & (test(/^text::/) | test(path))) | (package(effectcraft-ui-egui) & test(/text_edit|viewer_text/))' --no-fail-fast && echo "tests ok"
head=$(git rev-parse HEAD)
for pair in "bd30b905 7109ba61" "421466ec bd30b905" "428a9d10 421466ec" "514244a7 141ff7f0"; do
  set -- $pair
  echo "=== red-check $1 against $2 ==="
  git checkout -q --detach "$1" && cargo xtask red-check --base "$2" --share-target; echo "red-check $1 exit $?"
done
git checkout -q --detach "$head"
