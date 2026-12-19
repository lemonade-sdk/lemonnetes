"""docs-blocks.py's check, on a repository of its own, and the PowerShell check it adds after each statement."""

import importlib.util
import pathlib
import re
import subprocess
import sys

import pytest

SCRIPT = pathlib.Path(__file__).parent.parent / ".github" / "scripts" / "docs-blocks.py"
# docs-blocks.py is a script, by its hyphenated name, so it loads from its path.
SPEC = importlib.util.spec_from_file_location("docs_blocks", SCRIPT)
docs_blocks = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(docs_blocks)

GUIDE = """# A guide

## Install

```bash
echo install
```

## Remove

```bash
echo remove
```
"""


def check(tmp_path, runner, exempt=""):
    """docs-blocks.py check in a repository of GUIDE, with `runner` as a workflow and `exempt` as the exemptions."""
    (tmp_path / "docs").mkdir()
    (tmp_path / "docs" / "guide.md").write_text(GUIDE)
    (tmp_path / ".github" / "workflows").mkdir(parents=True)
    (tmp_path / ".github" / "workflows" / "check.yml").write_text(runner)
    (tmp_path / ".github" / "docs-blocks-exempt.toml").write_text(exempt)
    subprocess.run(["git", "init", "-q"], cwd=tmp_path, check=True)
    subprocess.run(["git", "add", "."], cwd=tmp_path, check=True)
    return subprocess.run(
        [sys.executable, str(SCRIPT), "check"],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        check=False,
    )


RUN_INSTALL = 'run: python3 .github/scripts/docs-blocks.py blocks docs/guide.md "## Install" "$dir" --language bash --count 1\n'
EXEMPT_REMOVE = (
    '["docs/guide.md"."## Remove"]\n"echo remove" = "Removes the host\'s install"\n'
)


def test_every_block_run_or_exempt_passes(tmp_path):
    done = check(tmp_path, RUN_INSTALL, EXEMPT_REMOVE)
    assert done.returncode == 0, done.stdout
    assert "2 bash and PowerShell blocks: 1 run in CI, 1 exempt" in done.stdout


def test_a_block_neither_run_nor_exempt_fails(tmp_path):
    done = check(tmp_path, RUN_INSTALL)
    assert done.returncode == 1
    assert "No job runs docs/guide.md:12's bash block, in ## Remove" in done.stdout


def test_a_block_both_run_and_exempt_fails(tmp_path):
    exempt = (
        EXEMPT_REMOVE
        + '\n["docs/guide.md"."## Install"]\n"echo install" = "Installs"\n'
    )
    done = check(tmp_path, RUN_INSTALL, exempt)
    assert done.returncode == 1
    assert "runs in CI and is exempt" in done.stdout


def test_a_runner_expecting_another_count_fails(tmp_path):
    done = check(tmp_path, RUN_INSTALL.replace("--count 1", "--count 2"), EXEMPT_REMOVE)
    assert done.returncode == 1
    assert (
        "runs 2 of docs/guide.md's ## Install bash blocks, and it has 1" in done.stdout
    )


def test_an_exemption_without_a_reason_or_a_block_fails(tmp_path):
    done = check(
        tmp_path, RUN_INSTALL, EXEMPT_REMOVE.replace("Removes the host's install", " ")
    )
    assert done.returncode == 1
    assert "with no reason" in done.stdout
    (tmp_path / "again").mkdir()
    done = check(
        tmp_path / "again", RUN_INSTALL, EXEMPT_REMOVE + '"echo gone" = "Was here"\n'
    )
    assert done.returncode == 1
    assert "and 0 do" in done.stdout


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


def test_one_block_goes_to_a_file_in_a_folder_not_yet_made(tmp_path):
    (tmp_path / "guide.md").write_text(GUIDE)
    out = tmp_path / "new" / "install.ps1"
    done = subprocess.run(
        [
            sys.executable,
            str(SCRIPT),
            "block",
            "guide.md",
            "## Install",
            str(out),
            "--containing",
            "echo install",
        ],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 0, done.stderr
    assert "echo install" in out.read_text(encoding="utf-8-sig")
