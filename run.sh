#!/usr/bin/env bash
# The factory's one command. The first start builds the program, which takes a few minutes. Later starts take a second.
#   ./run.sh                       start the factory and its website, http://127.0.0.1:8765 (Ctrl+C stops it)
#   ./run.sh setup                 prepare this computer for real agents (once)
#   ./run.sh doctor                see what is ready on this computer
#   ./run.sh order | run | status | show | change | sign | foundry     work with orders from the terminal
#   ./run.sh <command> --help      what a command takes
set -euo pipefail
cd "$(dirname "$0")"

if ! command -v cargo >/dev/null && [ -f "$HOME/.cargo/env" ]; then . "$HOME/.cargo/env"; fi
if ! command -v cargo >/dev/null; then
  echo "The factory is written in Rust, and Rust is not installed on this computer. This installs it for you only (no sudo):" >&2
  echo "  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh" >&2
  echo "Then run ./run.sh again." >&2
  exit 1
fi
if ! command -v cc >/dev/null; then
  echo "Rust needs a C compiler, and there is none on this computer. On Ubuntu this installs it:" >&2
  echo "  sudo apt install build-essential" >&2
  echo "Then run ./run.sh again." >&2
  exit 1
fi

# Building needs memory too. Where systemd can, the build gets a limit of its own, so that it cannot take the rest of the
# computer down.
build=(cargo build --release --locked -p factory)
limit=(systemd-run --user --scope --quiet --collect -p OOMPolicy=continue -p MemorySwapMax=256M -p MemoryMax=3G --)
if "${limit[@]}" true 2>/dev/null; then build=("${limit[@]}" "${build[@]}"); fi
if [ -x target/release/factory ]; then
  (sleep 3 && echo "Building the changed parts of the factory…" >&2) & note=$!
  "${build[@]}" --quiet || { kill $note 2>/dev/null; exit 1; }
  kill $note 2>/dev/null || true
else
  echo "Building the factory. This happens once and takes a few minutes." >&2
  "${build[@]}"
fi

# Without a command, the factory is started: `./run.sh` and `./run.sh --port 9000` mean `serve`.
case "${1:-}" in
  "") set -- serve ;;
  -h | --help) ;;
  -*) set -- serve "$@" ;;
esac
exec target/release/factory "$@"
