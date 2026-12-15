"""The annotations a failing end-to-end test leaves on a GitHub Actions run, which anyone can read."""

import pathlib
import re
import subprocess

import pytest
from conftest import annotate
from test_redact import BASH

STEP_SCRIPT = (
    pathlib.Path(__file__).parent.parent
    / ".github"
    / "scripts"
    / "annotate-failures.sh"
)

KEY = "l8s-" + "7e6d9d2e3f8d" + "4b1c" * 9 + "5ec7847069a30c8e24d248f0715927"

FAILURE = f"""gateway = <conftest.Lemonade object at 0x000001C1239E1E20>
keys = {{'finance': '{KEY[:16]}...{KEY[-30:]}', 'legal': '<KEY_LEGAL>', ...}}

    def test_a_tool(gateway, keys):
        status = call(keys["finance"])
>       assert status == 200, f"Bearer {KEY} got {{status}}"
E       AssertionError: Bearer {KEY} got 401 from api_key={KEY[4:]}, then {KEY[4:20]}...{KEY[-31:]}

tests/e2e/test_tools.py:10: AssertionError"""


def test_an_annotation_holds_no_part_of_a_key_even_cut_short(monkeypatch, capsys):
    monkeypatch.setenv("GITHUB_ACTIONS", "true")

    annotate("tests/e2e/test_tools.py::test_a_tool", FAILURE)

    shown = capsys.readouterr().out
    assert shown.startswith(
        "\n::error title=tests/e2e/test_tools.py%3A%3Atest_a_tool::"
    )
    assert "keys = " not in shown and "gateway = " not in shown
    assert "AssertionError: <redacted> got 401" in shown
    for hex_run in re.findall(r"[0-9a-fA-F]{8,}", KEY):
        for part in (hex_run[i : i + 8] for i in range(len(hex_run) - 7)):
            assert part not in shown, part


@pytest.mark.parametrize("environment", ["false", ""])
def test_nothing_is_annotated_outside_github_actions(monkeypatch, capsys, environment):
    monkeypatch.setenv("GITHUB_ACTIONS", environment)

    annotate("a test", FAILURE)

    assert capsys.readouterr().out == ""


@pytest.mark.skipif(
    BASH is None,
    reason="no bash but WSL's on PATH; CI's steps run the script with Git's",
)
def test_a_failed_steps_annotation_holds_no_part_of_a_key_from_its_output():
    printed = [
        f"cut short: {KEY[:20]}",
        f"api_key={KEY[4:]}",
        f"split across lines: {KEY[:30]}",
        f"{KEY[30:]} and the rest",
        "the last line",
    ]
    step = f'source "{STEP_SCRIPT.as_posix()}" part\n'
    step += "".join(f"echo '{line}'\n" for line in printed) + "false\n"

    # The step fails, as it must for the annotation.
    shown = subprocess.run(
        [BASH, "--noprofile", "--norc", "-eo", "pipefail", "-c", step],
        check=False,
        capture_output=True,
        text=True,
    ).stdout

    (annotation,) = [
        line
        for line in shown.splitlines()
        if line.startswith("::error title=Step failed::")
    ]
    assert "the last line" in annotation, annotation
    assert annotation.count("<redacted>") == 4, annotation
    for hex_run in re.findall(r"[0-9a-fA-F]{8,}", KEY):
        for part in (hex_run[i : i + 8] for i in range(len(hex_run) - 7)):
            assert part not in annotation, part


@pytest.mark.skipif(
    BASH is None,
    reason="no bash but WSL's on PATH; CI's steps run the script with Git's",
)
def test_a_step_that_changes_folder_still_names_its_failed_command(tmp_path):
    root = STEP_SCRIPT.parents[2]
    step = (
        "source .github/scripts/annotate-failures.sh\n"
        f'cd "{tmp_path.as_posix()}"\n'
        "echo 'the last line'\n"
        "no-such-command-in-this-step\n"
    )

    shown = subprocess.run(
        [BASH, "--noprofile", "--norc", "-eo", "pipefail", "-c", step],
        check=False,
        capture_output=True,
        text=True,
        cwd=root,
    ).stdout

    (annotation,) = [
        line
        for line in shown.splitlines()
        if line.startswith("::error title=Step failed::")
    ]
    assert "no-such-command-in-this-step exited with 127" in annotation, annotation
    assert "the last line" in annotation, annotation
