"""The registrar's pin check, as the chart renders it, on real files and their real hashes."""

import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys

import pytest
from conftest import rendered

MODEL = "user.Qwen3-0.6B"
REPO = "models--unsloth--Qwen3-0.6B-GGUF"
FILE = "Qwen3-0.6B-Q4_0.gguf"
PINNED = b"the weights as pinned"
MMPROJ = "mmproj-F16.gguf"

pytestmark = pytest.mark.skipif(
    sys.platform == "win32",
    reason="the registrar runs in Lemonade's Linux image, under sh",
)


def literal(text: str, header: str) -> str:
    """The YAML literal block that follows the first line of `text` ending in `header`, dedented.

    Args:
        text: Rendered YAML.
        header: How the block's line ends, such as `models.txt: |`.

    Returns:
        The block's text.
    """
    lines = text.splitlines()
    at = next(i for i, line in enumerate(lines) if line.endswith(header))
    indent = len(lines[at]) - len(lines[at].lstrip())
    block = []
    for line in lines[at + 1 :]:
        if line.strip() and len(line) - len(line.lstrip()) <= indent:
            break
        block.append(line)
    margin = min(len(line) - len(line.lstrip()) for line in block if line.strip())
    return "".join(line[margin:] + "\n" for line in block)


@pytest.fixture(scope="module")
def script() -> tuple[str, dict[str, str]]:
    """The registrar's script and the ConfigMap files it reads, as the chart renders them."""
    deployment = rendered("deployment.yaml")
    config_map = rendered("configmap.yaml")
    register = literal(deployment[deployment.index("- name: register\n") :], "- |")
    files = {
        name: literal(config_map, f"  {name}: |")
        for name in ("models.txt", "model-0.json")
    }
    return register, files


def registrar(
    tmp_path: pathlib.Path,
    script: tuple[str, dict[str, str]],
    served: str,
    call: str,
    mmproj: bool = False,
    revision: str | None = None,
) -> tuple[int, str]:
    """Runs one of the rendered registrar's functions on the model's snapshots under `tmp_path`, as the registrar does.

    Args:
        tmp_path: Holds the snapshots, and the ConfigMap's files in place of /etc/lemonade, as `tmp_path/etc`.
        script: From the `script` fixture.
        served: The snapshot the model's files last passed in.
        call: The function and its arguments, such as `precheck MODEL tmp_path/etc/model-0.json`.
        mmproj: Whether the model also has a vision projector, `MMPROJ`, pinned to `PINNED`, as a second role.
        revision: The revision pinned for the main role, if any.

    Returns:
        The function's status, and what it printed.
    """
    script, files = script
    etc = tmp_path / "etc"
    etc.mkdir(exist_ok=True)
    for name, text in files.items():
        (etc / name).write_text(text)
    (etc / "model-0-main.sha256").write_text(
        f"{hashlib.sha256(PINNED).hexdigest()}  {FILE}\n"
    )
    if revision is not None:
        (etc / "model-0-main.revision").write_text(f"{revision}\n")
    roles = ["main"]
    if mmproj:
        roles.append("mmproj")
        model = json.loads((etc / "model-0.json").read_text())
        model["checkpoints"]["mmproj"] = f"unsloth/Qwen3-0.6B-GGUF:{MMPROJ}"
        (etc / "model-0.json").write_text(json.dumps(model))
        (etc / "model-0-mmproj.sha256").write_text(
            f"{hashlib.sha256(PINNED).hexdigest()}  {MMPROJ}\n"
        )
        with (etc / "models.txt").open("a") as listed:
            listed.write(f"{MODEL} mmproj listed model-0-mmproj.sha256\n")
    state = tmp_path / "state"
    (state / "roots").mkdir(parents=True, exist_ok=True)
    (state / "roots" / MODEL).write_text(
        "".join(f"{role} {tmp_path}/hub/{REPO}/snapshots/{served}\n" for role in roles)
    )
    functions = "".join(
        m.group(0)
        for m in re.finditer(
            r"^(repositories|precheck|tag|pinned_sums)\(\) \{\n.*?^\}\n",
            script,
            re.MULTILINE | re.DOTALL,
        )
    )
    assert all(f"{name}()" in functions for name in ("repositories", "precheck", "tag"))
    run = f"set -u\nstate={state}\nhub={tmp_path}/hub\n{functions.replace('/etc/lemonade/', f'{etc}/')}"
    run += f'{call}\necho "status=$?"\n'
    # A read the check shouldn't make, as of a pipe, would block it for good.
    done = subprocess.run(
        ["sh", "-c", run], check=True, capture_output=True, text=True, timeout=60
    )
    status = int(re.findall(r"^status=(\d+)$", done.stdout, re.MULTILINE)[-1])
    return status, done.stdout


CHANGED = b"the weights, changed"
MISSING = "l8s: {model}'s main files are missing from {hub}/{repo}/snapshots/a-served"
DIFFERS = "l8s: {model} differs from its pins"


@pytest.mark.parametrize(
    ("snapshots", "mmproj", "revision", "status", "said"),
    [
        ({"a-served": {FILE: CHANGED}, "b-older": {}}, False, None, 2, DIFFERS),
        ({"a-served": {}, "b-older": {FILE: CHANGED}}, False, None, 3, MISSING),
        ({"a-served": {FILE: PINNED}, "b-older": {}}, False, None, 0, ""),
        ({"a-served": {MMPROJ: b"the projector, changed"}}, True, None, 2, DIFFERS),
        (
            {"a-served": {}},
            True,
            None,
            3,
            "l8s: {model}'s mmproj files are missing",
        ),
        ({}, False, None, 3, MISSING),
        ({"b-pinned-next": {FILE: PINNED}}, False, "a-served", 3, MISSING),
        ({"b-pinned-next": {FILE: PINNED}}, False, "b-pinned-next", 0, ""),
    ],
    ids=[
        "a served file that differs, though another snapshot lacks it",
        "a served file moved aside, though another snapshot's differs",
        "a served file that matches its pin",
        "a changed projector, though the main file beside it is missing",
        "a model whose roles are all only missing",
        "a served snapshot gone whole",
        "a snapshot of another revision than the pinned one",
        "the pinned revision's snapshot",
    ],
)
def test_the_precheck_passes_only_the_served_or_pinned_snapshot_whose_files_match(
    tmp_path, script, snapshots, mmproj, revision, status, said
):
    for name, files in snapshots.items():
        directory = tmp_path / "hub" / REPO / "snapshots" / name
        directory.mkdir(parents=True)
        for file, content in files.items():
            (directory / file).write_bytes(content)
    checked, printed = registrar(
        tmp_path,
        script,
        "a-served",
        f"precheck {MODEL} {tmp_path}/etc/model-0.json",
        mmproj=mmproj,
        revision=revision,
    )
    assert checked == status, printed
    assert said.format(model=MODEL, hub=tmp_path / "hub", repo=REPO) in printed
    if status == 0:
        (passed,) = [
            name for name, files in snapshots.items() if files.get(FILE) == PINNED
        ]
        assert (
            tmp_path / "state" / "roots" / MODEL
        ).read_text() == f"main {tmp_path}/hub/{REPO}/snapshots/{passed}\n"


def test_a_revision_pin_alone_changes_the_model_s_tag(tmp_path, script):
    (tmp_path / "hub" / REPO / "snapshots" / "a-served").mkdir(parents=True)
    (tmp_path / "hub" / REPO / "snapshots" / "a-served" / FILE).write_bytes(PINNED)
    call = f"tag {MODEL} model-0.json"
    _, before = registrar(tmp_path, script, "a-served", call, revision="a-served")
    _, after = registrar(tmp_path, script, "a-served", call, revision="b-pinned")
    assert before.splitlines()[0] != after.splitlines()[0], (before, after)


def test_a_pipe_in_a_served_file_s_place_differs_without_being_read(tmp_path, script):
    (tmp_path / "hub" / REPO / "snapshots" / "a-served").mkdir(parents=True)
    os.mkfifo(tmp_path / "hub" / REPO / "snapshots" / "a-served" / FILE)
    status, said = registrar(
        tmp_path, script, "a-served", f"precheck {MODEL} {tmp_path}/etc/model-0.json"
    )
    assert status == 2, said
    assert f"{FILE}: FAILED" in said, said
    assert "l8s: a pinned path isn't a regular file, so it isn't read" in said, said


def test_a_pipe_beside_a_changed_file_fails_both_and_the_changed_file_is_still_hashed(
    tmp_path, script
):
    served = tmp_path / "hub" / REPO / "snapshots" / "a-served"
    served.mkdir(parents=True)
    (served / FILE).write_bytes(CHANGED)
    os.mkfifo(served / MMPROJ)
    pins = tmp_path / "etc" / "model-0-main.sha256"
    call = (
        f"printf '%s  %s\\n' {hashlib.sha256(PINNED).hexdigest()} {MMPROJ} >> {pins}; "
        f"cd {served} && pinned_sums {pins} --strict"
    )
    status, said = registrar(tmp_path, script, "a-served", call)
    assert status != 0, said
    assert f"{FILE}: FAILED" in said, said
    assert f"{MMPROJ}: FAILED" in said, said
