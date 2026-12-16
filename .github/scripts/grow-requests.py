"""Reads the grow job's requests and marks, checks that every request outside the grow succeeded
with the one key, and measures the grow's pauses: each run of failed requests, and the slowest
success, which waited at the gateway for an engine."""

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
grow, grown = marks["grow"], marks["grown"]
in_grow = [r for r in requests if r[1] >= grow and r[0] <= grown]
outside = [r for r in requests if r not in in_grow]
refused = [r for r in requests if r[2] in ("401", "403")]
if refused:
    problems.append(f"alice's key was refused {len(refused)} times: {refused[:3]}")
failed_outside = [r for r in outside if r[2] != "200"]
if failed_outside:
    problems.append(
        f"{len(failed_outside)} requests outside the grow failed, the first {failed_outside[:3]}"
    )
after = [r for r in requests if r[0] > marks["shrunk"]]
if not after or any(r[2] != "200" for r in after):
    problems.append("the requests after the shrink didn't all succeed")

# Runs of failed requests during the grow, each from its first failure's start to the next
# success's start.
windows = []
run = None
for start, _, code in in_grow:
    if code != "200":
        run = run or start
    elif run is not None:
        windows.append((run, start))
        run = None
if run is not None:
    windows.append((run, grown))
if len(windows) > 2:
    problems.append(
        f"the grow failed requests in {len(windows)} separate runs, more than its two pauses"
    )
slowest = max((end - start for start, end, code in in_grow if code == "200"), default=0)

print("### Growing one host to two, and back")
print(
    f"- Requests: {len(requests)}, {len(in_grow)} during the grow, which took {grown - grow:.0f} s."
)
for n, (begin, end) in enumerate(windows, 1):
    print(
        f"- Pause {n}: requests failed for {end - begin:.1f} s, from {begin - grow:.0f} s into the grow."
    )
if not windows:
    print("- No request failed during the grow.")
print(f"- The slowest success during the grow took {slowest:.1f} s.")
shrink = [r for r in requests if r[1] >= marks["shrink"] and r[0] <= marks["shrunk"]]
print(
    f"- The shrink took {marks['shrunk'] - marks['shrink']:.0f} s, with {len(shrink)} requests, all succeeding."
    if all(r[2] == "200" for r in shrink)
    else f"- The shrink failed {sum(r[2] != '200' for r in shrink)} of {len(shrink)} requests."
)
for problem in problems:
    print(f"::error::{problem}")
sys.exit(1 if problems else 0)
