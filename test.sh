#!/usr/bin/env bash
# Runs every test, many at once. No network, no model calls.
#   ./test.sh                  everything
#   ./test.sh engine guard     only tests whose crate, module or name has one of these words
#   ./test.sh --jobs 3         fewer at once
cd "$(dirname "$0")" && exec python3 tests/run.py "$@"
