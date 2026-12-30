"""The filter scan.yml runs Trivy's SARIF through before the Security tab gets it."""

import json
import re
import subprocess
import sys

from conftest import ROOT

SCRIPT = ROOT / ".github" / "scripts" / "sarif-without-kernel.py"
# Trivy 0.76.2's SARIF for Lemonade's image v2026.49.0, with three of its 322 linux-libc-dev results and every other one.
FIXTURE = ROOT / "tests" / "unit" / "fixtures" / "trivy-lemonade-server-v2026.49.0.sarif"


def packages(sarif):
    return sorted(re.match(r"Package: (\S+)", r["message"]["text"]).group(1) for r in sarif["runs"][0]["results"])


def test_only_the_kernel_s_results_go(tmp_path):
    out = tmp_path / "trivy.sarif"

    subprocess.run([sys.executable, str(SCRIPT), str(FIXTURE), str(out)], check=True)

    before = json.loads(FIXTURE.read_text())
    after = json.loads(out.read_text())
    assert [p for p in packages(before) if p != "linux-libc-dev"] == packages(after)
    assert packages(after) == ["libc-bin", "libc-dev-bin", "libc-devtools", "libc6", "libc6-dev", "login", "passwd"]
    rules = after["runs"][0]["tool"]["driver"]["rules"]
    assert all(rules[r["ruleIndex"]]["id"] == r["ruleId"] for r in after["runs"][0]["results"])
