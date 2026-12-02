#!/usr/bin/env python3
"""Flaky for one known reason: the expected output was recorded in UTC.

The test renders a log line for a fixed timestamp in local time and compares it
with a snapshot taken on a machine whose time zone was UTC.
"""
import time

SNAPSHOT = "1970-01-01 00:00 job started"


def render(ts, message):
    return time.strftime("%Y-%m-%d %H:%M", time.localtime(ts)) + " " + message


def test_log_line_matches_snapshot():
    line = render(0, "job started")
    assert line == SNAPSHOT, f"{line!r} != {SNAPSHOT!r}"


if __name__ == "__main__":
    test_log_line_matches_snapshot()
    print("ok")
