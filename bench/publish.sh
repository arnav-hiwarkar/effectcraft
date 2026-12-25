#!/bin/bash
# Keep files as a branch of the fork: publish.sh NAME FILE...
n=$1; shift; d=$(mktemp -d); cp "$@" "$d"/ 2>/dev/null
cd "$d" && git init -q && git add -A && git -c user.name=bench -c user.email=bench@localhost commit -qm "$n" &&
git push -qf "https://x-access-token:$GH_TOKEN@github.com/$GITHUB_REPOSITORY.git" HEAD:refs/heads/bench-results/$n
