#!/usr/bin/env bash
# Start the factory dashboard: sets up .venv on first run, then serves http://127.0.0.1:8765
set -euo pipefail
cd "$(dirname "$0")"
if [ ! -x .venv/bin/python ]; then
  python3 -m venv .venv
  .venv/bin/pip install -q fastapi uvicorn pytest httpx
fi
exec .venv/bin/python -m factory serve "$@"
