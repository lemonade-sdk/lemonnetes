"""The annotations a failing end-to-end test leaves on a GitHub Actions run, which anyone can read."""

import os
import pathlib
import re
import subprocess

import pytest
from conftest import annotate
from test_redact import BASH

SCRIPTS = pathlib.Path(__file__).parent.parent / ".github" / "scripts"
STEP_SCRIPT = SCRIPTS / "annotate-failures.sh"
ANNOTATE = SCRIPTS / "annotate.sh"

KEY = "l8s-" + "7e6d9d2e3f8d" + "4b1c" * 9 + "5ec7847069a30c8e24d248f0715927"
# As l8s key create makes one: l8s- and 32 random bytes in lowercase hex.
MINTED = "l8s-" + "c0ffee5a" * 2 + "9d1e4b7f" * 4 + "a3c5e7f1" * 2
OBJECTS = 'MountVolume.SetUp failed for volume "ca" : configmap "l8s-ca" not found; secret "l8s-key" not found'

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


def test_an_annotation_masks_a_minted_key_and_keeps_object_names(monkeypatch, capsys):
    monkeypatch.setenv("GITHUB_ACTIONS", "true")

    annotate("a test", f"refused {MINTED} after {OBJECTS}")

    shown = capsys.readouterr().out
    assert MINTED[4:12] not in shown
    assert f"refused <redacted> after {OBJECTS}" in shown


@pytest.mark.parametrize("environment", ["false", ""])
def test_nothing_is_annotated_outside_github_actions(monkeypatch, capsys, environment):
    monkeypatch.setenv("GITHUB_ACTIONS", environment)

    annotate("a test", FAILURE)

    assert capsys.readouterr().out == ""


needs_bash = pytest.mark.skipif(
    BASH is None,
    reason="no bash but WSL's on PATH; CI's steps run the script with Git's",
)


def annotations(script, cwd=None, env=None, given=None):
    """Runs `script` as CI runs a step, and returns the annotations it printed.

    Args:
        script: The step's lines.
        cwd: Its folder, the repository's root by default.
        env: Its environment, by default this one's outside a composite action's step, which
            CI's e2e action runs these tests in.
        given: Its standard input.

    Returns:
        Each annotation line, each a dict of its `level`, `title`, and `message`, unescaped.
    """
    if env is None:
        env = {k: v for k, v in os.environ.items() if k != "GITHUB_ACTION_PATH"}
    shown = subprocess.run(
        [BASH, "--noprofile", "--norc", "-eo", "pipefail", "-c", script],
        check=False,
        capture_output=True,
        text=True,
        cwd=cwd or SCRIPTS.parents[1],
        env=env,
        input=given,
    ).stdout
    found = []
    for line in shown.splitlines():
        printed = re.fullmatch(r"::(error|warning|notice) title=([^:]*)::(.*)", line)
        if printed:
            level, title, message = printed.groups()
            for escaped, plain in (
                ("%0A", "\n"),
                ("%2C", ","),
                ("%3A", ":"),
                ("%25", "%"),
            ):
                title, message = (
                    title.replace(escaped, plain),
                    message.replace(escaped, plain),
                )
            found.append({"level": level, "title": title, "message": message})
    return found


@needs_bash
def test_a_failed_steps_annotation_holds_no_part_of_a_key_from_its_output():
    printed = [
        f"cut short: {KEY[:20]}",
        f"api_key={KEY[4:]}",
        f"split across lines: {KEY[:30]}",
        f"{KEY[30:]} and the rest",
        "the last line",
    ]
    step = f'source "{STEP_SCRIPT.as_posix()}" "Try it\'s steps, as written"\n'
    step += "".join(f"echo '{line}'\n" for line in printed) + "false\n"

    (annotation,) = annotations(step)

    assert annotation["level"] == "error"
    assert annotation["title"] == "Try it's steps, as written failed"
    assert "the last line" in annotation["message"], annotation
    assert annotation["message"].count("<redacted>") == 4, annotation
    for hex_run in re.findall(r"[0-9a-fA-F]{8,}", KEY):
        for part in (hex_run[i : i + 8] for i in range(len(hex_run) - 7)):
            assert part not in annotation["message"], part


@needs_bash
def test_a_step_that_changes_folder_still_names_its_failed_command(tmp_path):
    step = (
        'source .github/scripts/annotate-failures.sh "a step"\n'
        f'cd "{tmp_path.as_posix()}"\n'
        "echo 'the last line'\n"
        "no-such-command-in-this-step\n"
    )

    (annotation,) = annotations(step)

    assert annotation["message"].startswith(
        "no-such-command-in-this-step exited with 127; the step's output ended:\n"
    ), annotation
    assert "the last line" in annotation["message"], annotation


@needs_bash
def test_a_long_outputs_annotation_keeps_its_command_and_last_lines_within_the_runners_4096_characters():
    step = (
        'source .github/scripts/annotate-failures.sh "a step"\n'
        'for i in $(seq 1 60); do echo "line $i $(printf "x%.0s" $(seq 1 400))"; done\n'
        "echo 'the last line'\n"
        "false\n"
    )

    (annotation,) = annotations(step)

    lines = annotation["message"].split("\n")
    assert lines[0] == "false exited with 1; the step's output ended:"
    assert lines[-1] == "the last line"
    assert lines[-2].startswith("line 60 x") and len(lines[-2]) == 300
    assert not any(line.startswith("line 1 ") for line in lines)
    assert len(annotation["message"]) <= 3900


@needs_bash
def test_a_step_must_name_itself():
    step = "source .github/scripts/annotate-failures.sh\necho 'not reached'\n"

    shown = subprocess.run(
        [BASH, "--noprofile", "--norc", "-eo", "pipefail", "-c", step],
        check=False,
        capture_output=True,
        text=True,
        cwd=SCRIPTS.parents[1],
    )

    assert shown.returncode != 0
    assert "not reached" not in shown.stdout
    assert "the step's name" in shown.stderr


@needs_bash
@pytest.mark.parametrize("action_path", ["", "/runner/_actions/e2e-cpu"])
def test_only_a_composite_actions_step_notes_its_time(action_path):
    env = {**os.environ, "GITHUB_ACTION_PATH": action_path}

    shown = annotations(
        'source .github/scripts/annotate-failures.sh "install"\necho done\n', env=env
    )

    timed = [a for a in shown if a["level"] == "notice" and a["title"] == "timing"]
    assert len(timed) == (1 if action_path else 0), shown


@needs_bash
def test_a_cluster_warning_escapes_its_title_and_masks_its_lines():
    logs = (
        "gateway listening on :8443\n"
        f"Authorization: Bearer {KEY}\n"
        "request with api_key=supersecret12 refused\n"
        f"{KEY[4:40]}\n"
    )

    (annotation,) = annotations(
        f'bash "{ANNOTATE.as_posix()}" warning "The gateway\'s log, its last 30 lines: current" "kubectl logs:"',
        given=logs,
    )

    assert annotation["level"] == "warning"
    assert annotation["title"] == "The gateway's log, its last 30 lines: current"
    assert annotation["message"] == (
        "kubectl logs:\n"
        "gateway listening on :8443\n"
        "Authorization: Bearer <redacted>\n"
        "request with api_key=<redacted> refused\n"
        "<redacted>"
    )


@needs_bash
def test_a_warning_masks_a_minted_key_and_keeps_object_names():
    (annotation,) = annotations(
        f'bash "{ANNOTATE.as_posix()}" warning "Its last events"',
        given=f"{OBJECTS}\nloaded {MINTED}\ncut short: {MINTED[:40]}\n",
    )

    assert annotation["message"] == (
        f"{OBJECTS}\nloaded <redacted>\ncut short: <redacted>"
    )


@needs_bash
@pytest.mark.parametrize(
    "token",
    [
        "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJhbGljZSJ9.c2lnbmF0dXJl",
        "Zx9QwErTyU-AbCdEfGhIjKlMnOpQrStUv",
    ],
    ids=["a JWT", "a Coder session token"],
)
def test_a_warning_masks_a_bearer_token_without_hex_runs(token):
    (annotation,) = annotations(
        f'bash "{ANNOTATE.as_posix()}" warning "Its log"',
        given=f"Authorization: Bearer {token}\nsent bearer {token}, refused\n",
    )

    assert annotation["message"] == (
        "Authorization: Bearer <redacted>\nsent bearer <redacted> refused"
    )
