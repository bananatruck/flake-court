#!/usr/bin/env python3
"""Flaky for one known reason: the second test depends on the first.

test_lookup relies on the user that test_create leaves in a module-level
registry, so it fails whenever it runs first.
Usage: order_dependent.py forward|reverse
"""
import sys

REGISTRY = {}


def test_create():
    REGISTRY["ada"] = {"id": 1}
    assert REGISTRY["ada"]["id"] == 1


def test_lookup():
    assert "ada" in REGISTRY, "user 'ada' not found: did test_create run first?"


TESTS = [test_create, test_lookup]

if __name__ == "__main__":
    order = sys.argv[1] if len(sys.argv) > 1 else "forward"
    for test in reversed(TESTS) if order == "reverse" else TESTS:
        test()
        print(f"{test.__name__} ok")
