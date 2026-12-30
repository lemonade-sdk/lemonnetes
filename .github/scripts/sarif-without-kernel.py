"""Drops the kernel's packages from Trivy's SARIF: a container runs its host's kernel, never its image's."""

import argparse
import json
import re

KERNEL = re.compile(r"linux-(image|modules|headers)-.+|kernel")

parser = argparse.ArgumentParser()
parser.add_argument("sarif", help="Trivy's SARIF")
parser.add_argument("out", help="where to write it without the kernel's results")
args = parser.parse_args()

with open(args.sarif) as f:
    sarif = json.load(f)
for run in sarif["runs"]:
    rules = run["tool"]["driver"].get("rules", [])
    kept = []
    for result in run["results"]:
        package = re.match(r"Package: (\S+)", result["message"]["text"]).group(1)
        title = rules[result["ruleIndex"]]["shortDescription"]["text"]
        # linux-libc-dev is built from the kernel's source; its kernel CVEs say so in their titles.
        if KERNEL.fullmatch(package) or (package == "linux-libc-dev" and title.startswith("kernel:")):
            continue
        kept.append(result)
    run["results"] = kept
with open(args.out, "w") as f:
    json.dump(sarif, f)
