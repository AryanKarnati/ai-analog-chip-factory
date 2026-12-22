#!/usr/bin/env bash
# Run the whole test suite in parallel. Tests are split into chunks of at most 12, one pytest process per chunk;
# each whole-order test gets its own process. Nothing is skipped: every collected test is in exactly one chunk.
#   ./test.sh                 everything, 8 processes at once
#   JOBS=3 ./test.sh          fewer at once
#   ./test.sh engine taskloop only tests/test_engine.py and tests/test_taskloop.py
# Exit code 0 only when every chunk passed. A chunk's output is shown only when it failed.
set -uo pipefail
cd "$(dirname "$0")"
export PY=.venv/bin/python
JOBS=${JOBS:-8}
CHUNK=12
OUT=$(mktemp -d -t factory-tests-XXXXXX)
trap 'rm -rf "$OUT"' EXIT

files=()
if [ $# -gt 0 ]; then for n in "$@"; do files+=("tests/test_$n.py"); done; else files=(tests); fi
if ! $PY -m pytest --collect-only -q -o addopts= -p no:cacheprovider "${files[@]}" >"$OUT/collect.log" 2>&1; then
  tail -40 "$OUT/collect.log"; echo "The tests could not be collected."; exit 1
fi
grep '::' "$OUT/collect.log" >"$OUT/ids"
total=$(wc -l <"$OUT/ids")

# the slow files first, so a long chunk never starts last
$PY - "$OUT" "$CHUNK" <<'P'
import sys
from pathlib import Path
out, size = Path(sys.argv[1]), int(sys.argv[2])
by_file = {}
for line in (out / "ids").read_text().splitlines():
    by_file.setdefault(line.split("::", 1)[0], []).append(line)
slow = ["e2e_dryrun", "taskloop", "tools", "engine", "cli", "foundry", "backends", "loops", "server"]
def rank(name):
    stem = Path(name).stem[len("test_"):]
    return slow.index(stem) if stem in slow else len(slow)
n = 0
for name in sorted(by_file, key=rank):
    ids = by_file[name]
    step = 1 if "e2e" in name else size
    # deal the tests out like cards, so slow neighbours do not end up in one chunk
    chunks = max(1, -(-len(ids) // step))
    for i in range(chunks):
        (out / f"chunk-{n:03d}-{Path(name).stem[5:]}-{i + 1}").write_text("\n".join(ids[i::chunks]) + "\n")
        n += 1
P

run_chunk() {
  local ids=$1 name log start
  name=$(basename "$ids"); log="$ids.log"; start=$(date +%s)
  if $PY -m pytest -q -o addopts= -p no:cacheprovider --basetemp="$ids.tmp" "@$ids" >"$log" 2>&1; then
    printf 'ok    %3ss  %-28s %s\n' "$(($(date +%s) - start))" "${name#chunk-*-}" "$(grep -oE '[0-9]+ passed.* in' "$log" | tail -1 | sed 's/ in$//')"
  else
    printf 'FAIL  %3ss  %s\n' "$(($(date +%s) - start))" "${name#chunk-*-}"
    touch "$(dirname "$ids")/failed"
    tail -70 "$log" | sed 's/^/    /'
  fi
  rm -rf "$ids.tmp"
}
export -f run_chunk

began=$(date +%s)
find "$OUT" -name 'chunk-*' ! -name '*.log' ! -name '*.tmp' -print0 | sort -z | xargs -0 -P "$JOBS" -I{} bash -c 'run_chunk "$1"' _ {}
# pytest's own totals are the last line of each log; a log's other lines can hold look-alikes ("19:25:26 error")
ran=$(for log in "$OUT"/chunk-*.log; do tail -1 "$log"; done | grep -oE '[0-9]+ (passed|skipped|failed|error|xfailed|xpassed)' | awk '{s += $1} END {print s + 0}')
if [ -e "$OUT/failed" ]; then echo "Some tests failed ($ran of $total ran, $(($(date +%s) - began)) s)."; exit 1; fi
if [ "$ran" != "$total" ]; then echo "Only $ran of $total tests ran."; exit 1; fi
echo "All $total tests ran, none failed ($(($(date +%s) - began)) s)."
