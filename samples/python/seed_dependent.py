#!/usr/bin/env python3
"""Flaky for one known reason: the outcome depends on the random seed.

The test shuffles a work queue and asserts that the urgent job lands in the
first half. For about half of all seeds it does not.
Usage: seed_dependent.py SEED
"""
import random
import sys


def test_urgent_job_is_scheduled_early(seed):
    rng = random.Random(seed)
    jobs = [f"job-{i}" for i in range(9)] + ["urgent"]
    rng.shuffle(jobs)
    position = jobs.index("urgent")
    assert position < 5, f"urgent job scheduled at position {position} with seed {seed}"


if __name__ == "__main__":
    test_urgent_job_is_scheduled_early(int(sys.argv[1]))
    print("ok")
