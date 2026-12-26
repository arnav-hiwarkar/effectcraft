#!/bin/bash
set -euo pipefail
exec python3 -u "$(dirname "$0")/quality.py" "$1"
