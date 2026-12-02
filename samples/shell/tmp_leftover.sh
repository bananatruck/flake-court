#!/usr/bin/env sh
# Flaky for one known reason: state left behind in the temporary directory.
# The test takes a lock file in TMPDIR and removes it only when it fails, so
# the next run that shares the same TMPDIR finds the lock and gives up.
set -u
lock="${TMPDIR:-/tmp}/report-builder.lock"
if [ -e "$lock" ]; then
  echo "lock $lock already held: is another report build running?" >&2
  exit 1
fi
: > "$lock"
trap 'rm -f "$lock"' INT TERM
result=$(printf 'a\nb\nc\n' | wc -l)
if [ "$result" -ne 3 ]; then
  rm -f "$lock"
  exit 1
fi
echo ok
