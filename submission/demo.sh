#!/usr/bin/env bash
# The demo: build, then put three sample tests on trial. The video shows the seed trial.
# Every command is echoed before it runs; nothing is typed by hand.
set -euo pipefail
cd "$(dirname "$0")/.."

# The evidence file is scratch: never overwrite one that is already there (a
# symlink counts, even one that points nowhere), and remove ours however the
# script ends.
if [ -e seed-trial.json ] || [ -L seed-trial.json ]; then
  echo "demo.sh: seed-trial.json already exists here; move it away first" >&2
  exit 1
fi
trap 'rm -f seed-trial.json' EXIT

show() {
  printf '$ %s\n' "$*"
  "$@"
  printf '\n'
}

show cargo build --release --quiet --bins --examples
show ./target/release/flake-court probe -- python3 samples/python/seed_dependent.py '{seed}'
show ./target/release/flake-court trial --quiet --trial-seed 42 --json seed-trial.json -- python3 samples/python/seed_dependent.py '{seed}'
show ./target/release/flake-court trial --quiet --trial-seed 42 -- bash samples/shell/locale_decimal.sh
show ./target/release/flake-court trial --quiet --trial-seed 42 --runs 15 -- ./target/release/examples/port_clash
show python3 -I submission/show-evidence.py seed-trial.json seed 3
