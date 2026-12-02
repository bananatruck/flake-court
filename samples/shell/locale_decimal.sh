#!/usr/bin/env bash
# Flaky for one known reason: printf follows the locale's decimal separator.
# The test formats a price and expects a decimal point, which only holds in
# locales that use one.
set -u
price=$(printf '%.2f' 1999 2>&1)
total="${price} EUR"
if [ "$total" != "1999.00 EUR" ]; then
  echo "expected '1999.00 EUR', got '$total' (LC_ALL=${LC_ALL:-unset})" >&2
  exit 1
fi
echo ok
