"""The filter scan.yml runs Trivy's SARIF through before the Security tab gets it."""

import json
import re
import subprocess
import sys

import pytest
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


def one_result(package, rule_of):
    """The fixture with one result: its first linux-libc-dev one, renamed to package, under the rule of rule_of's result."""
    sarif = json.loads(FIXTURE.read_text())
    run = sarif["runs"][0]
    result = next(r for r in run["results"] if r["message"]["text"].startswith("Package: linux-libc-dev\n"))
    rule = next(r for r in run["results"] if r["message"]["text"].startswith(f"Package: {rule_of}\n"))
    result["message"]["text"] = result["message"]["text"].replace("linux-libc-dev", package, 1)
    result["ruleId"], result["ruleIndex"] = rule["ruleId"], rule["ruleIndex"]
    run["results"] = [result]
    return sarif


@pytest.mark.parametrize(
    ("package", "rule_of", "kept"),
    [
        ("linux-image-6.8.0-151-generic", "linux-libc-dev", False),
        ("linux-modules-6.8.0-151-generic", "linux-libc-dev", False),
        ("linux-headers-6.8.0-151", "linux-libc-dev", False),
        ("kernel", "linux-libc-dev", False),
        # A kernel package's name goes whatever its title says.
        ("linux-image-6.8.0-151-generic", "libc6", False),
        # linux-libc-dev's result stays when its title isn't the kernel's.
        ("linux-libc-dev", "libc6", True),
        ("linux-base", "libc6", True),
    ],
)
def test_each_kernel_package_goes_and_others_stay(tmp_path, package, rule_of, kept):
    sarif = tmp_path / "in.sarif"
    out = tmp_path / "out.sarif"
    sarif.write_text(json.dumps(one_result(package, rule_of)))

    subprocess.run([sys.executable, str(SCRIPT), str(sarif), str(out)], check=True)

    assert packages(json.loads(out.read_text())) == ([package] if kept else [])
