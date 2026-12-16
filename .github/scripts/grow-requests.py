"""Reads the grow job's requests and marks, checks that every request outside the switch to several
hosts succeeded with the one key, and measures the switch's pauses: each run of failed requests,
and the slowest success, which waited at the gateway for an engine. Each request counts in the part
it started in, and a pause lasts until its last failed request ended."""

import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("requests", help="each line: start, end, HTTP status")
parser.add_argument("marks", help="each line: a mark's name and time")
args = parser.parse_args()

with open(args.requests, encoding="utf-8") as file:
    requests = [
        (float(start), float(end), code)
        for start, end, code in (line.split() for line in file if line.strip())
    ]
with open(args.marks, encoding="utf-8") as file:
    marks = {name: float(at) for name, at in (line.split() for line in file)}


problems = []
# Started in the switch, for its numbers; any that ran during it may fail.
switch = [
    r
    for r in requests
    if "switch" in marks and marks["switch"] <= r[0] <= marks["switched"]
]
during = [
    r
    for r in requests
    if "switch" in marks and r[1] >= marks["switch"] and r[0] <= marks["switched"]
]
refused = [r for r in requests if r[2] in ("401", "403")]
if refused:
    problems.append(f"alice's key was refused {len(refused)} times: {refused[:3]}")
failed_outside = [r for r in requests if r not in during and r[2] != "200"]
if failed_outside:
    problems.append(
        f"{len(failed_outside)} requests outside the switch to several hosts failed, the first {failed_outside[:3]}"
    )
after = [r for r in requests if r[0] > marks["shrunk"]]
if not after or any(r[2] != "200" for r in after):
    problems.append("the requests after the shrink didn't all succeed")

# Runs of failed requests that started in the switch, each from its first failure's start to its
# last failure's end, however long that request hung.
windows = []
run = None
for start, end, code in switch:
    if code != "200":
        run = (run[0] if run else start, end)
    elif run is not None:
        windows.append(run)
        run = None
if run is not None:
    windows.append(run)
if len(windows) > 2:
    problems.append(
        f"the switch failed requests in {len(windows)} separate runs, more than its two pauses"
    )

print("### Serving one host, then two, then one again")
print(f"- Requests: {len(requests)}.")
if "switch" in marks:
    slowest = max(
        (end - start for start, end, code in switch if code == "200"), default=0
    )
    print(
        f"- The switch to several hosts took {marks['switched'] - marks['switch']:.0f} s, with {len(switch)} requests."
    )
    for n, (begin, end) in enumerate(windows, 1):
        print(
            f"  - Pause {n}: requests failed for {end - begin:.1f} s, from {begin - marks['switch']:.0f} s into it."
        )
    if not windows:
        print("  - No request failed.")
    print(f"  - The slowest success took {slowest:.1f} s.")
for begin, end, what in [
    ("join", "joined", "A host joining"),
    ("shrink", "shrunk", "The shrink"),
]:
    if begin not in marks:
        continue
    these = [r for r in requests if marks[begin] <= r[0] <= marks[end]]
    failed = sum(r[2] != "200" for r in these)
    slowest = max((r[1] - r[0] for r in these), default=0)
    print(
        f"- {what} took {marks[end] - marks[begin]:.0f} s, with {len(these)} requests, {failed} failing, the slowest {slowest:.1f} s."
    )
for problem in problems:
    print(f"::error::{problem}")
sys.exit(1 if problems else 0)
