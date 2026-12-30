"""Drops the kernel's packages from Trivy's SARIF: a container runs its host's kernel, never its image's."""

import argparse
import json
import re

# linux-libc-dev is built from the kernel's source, whose CVEs Trivy titles "kernel: …" only for some distributions.
KERNEL = re.compile(r"linux-(image|modules|headers)-.+|linux-libc-dev|kernel")

parser = argparse.ArgumentParser()
parser.add_argument("sarif", help="Trivy's SARIF")
parser.add_argument("out", help="where to write it without the kernel's results")
args = parser.parse_args()

with open(args.sarif) as f:
    sarif = json.load(f)
for run in sarif["runs"]:
    run["results"] = [
        r for r in run["results"] if not KERNEL.fullmatch(re.match(r"Package: (\S+)", r["message"]["text"]).group(1))
    ]
with open(args.out, "w") as f:
    json.dump(sarif, f)
