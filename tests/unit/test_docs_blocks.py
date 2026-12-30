"""The check docs-blocks.py adds after each PowerShell statement, without which a failed program in a doc's step would
let the step pass."""

import importlib.util
import re

import pytest
from conftest import ROOT

SCRIPT = ROOT / ".github" / "scripts" / "docs-blocks.py"
# docs-blocks.py is a script, by its hyphenated name, so it loads from its path.
SPEC = importlib.util.spec_from_file_location("docs_blocks", SCRIPT)
docs_blocks = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(docs_blocks)


@pytest.mark.parametrize(
    ("lines", "checks"),
    [
        (["l8s user add alice", "l8s env | Invoke-Expression"], [1, 2]),
        # A statement across lines is checked once, after it ends.
        (["$job = Start-Job {", "  kubectl get pods", "}", "Get-Job"], [3, 4]),
        (["curl.exe -fsSL `", "  -o file https://example.com"], [2]),
        (["Get-Content file |", "  Select-Object -Last 1"], [2]),
        # Blank lines and comments are not statements.
        (["# a comment", "", "Get-Date"], [3]),
        # A here-string's lines are its text, checked once with the statement it ends.
        (['@"', "kind: Secret", "  name: $name", '"@ | kubectl apply -f -'], [4]),
        (
            [
                "$script = @'",
                "import sys",
                "print(sys.argv)",
                "'@",
                "$script | python3 -",
            ],
            [4, 5],
        ),
        # A string that ends in @ opens no here-string, so the program after it is checked too.
        (["Write-Output '@'", "kubectl get pods"], [1, 2]),
        (['Write-Output "@"', "kubectl get pods"], [1, 2]),
        (["Write-Output 'a @'", "kubectl get pods"], [1, 2]),
        (["Write-Output 'it''s @'", "kubectl get pods"], [1, 2]),
        (['Write-Output "say `"@"', "kubectl get pods"], [1, 2]),
    ],
)
def test_powershell_gets_a_check_after_each_complete_statement(lines, checks):
    script = docs_blocks.checked(lines, "docs/guide.md", 1)
    checked_lines = re.findall(r"docs/guide\.md:(\d+) exited with", script)
    assert [int(n) for n in checked_lines] == checks, script


def test_only_the_blueprints_a_job_runs_have_their_blocks_extracted():
    extracted = set(
        re.findall(
            r"^    ([a-z-]+)\)$",
            (ROOT / ".github/scripts/blueprint-blocks.sh").read_text(),
            re.MULTILINE,
        )
    )
    run = set(
        re.findall(
            r"^ +- playbook: ([a-z-]+)$",
            (ROOT / ".github/workflows/check.yml").read_text(),
            re.MULTILINE,
        )
    )
    assert extracted == run
