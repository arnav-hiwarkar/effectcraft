set -e
cargo --version; cargo nextest --version; git log --oneline -3
cargo metadata --locked --format-version 1 --no-deps >/dev/null && echo metadata ok
