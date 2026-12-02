"""Print the first runs of one arm of a Flake Court JSON report.

Usage: python3 -I submission/show-evidence.py REPORT.json ARM [COUNT]
"""
import json
import sys

report = json.load(open(sys.argv[1]))
name = sys.argv[2]
count = int(sys.argv[3]) if len(sys.argv) > 3 else 3
arm = next(a for a in report["arms"] if a["name"] == name)
print(f"{name} arm: first {count} of {len(arm['runs'])} runs")
for run in arm["runs"][:count]:
    print(json.dumps(run))
