"""The registrar's pin check, as the chart renders it, on real files and their real hashes."""

import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys

import pytest

ROOT = pathlib.Path(__file__).parents[1]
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
def rendered() -> tuple[str, dict[str, str]]:
    """The registrar's script and the ConfigMap files it reads, as the chart renders them on the CPU with one engine."""
    engines = json.loads((ROOT / "tests/e2e/engines.json").read_text())
    finance = [e for e in engines["engines"] if e["name"] == "finance"]
    command = ["helm", "template", "lemonade", str(ROOT / "deploy/chart/lemonnetes")]
    command += [
        "-f",
        str(ROOT / "tests/e2e/models.yaml"),
        "--set-json",
        f"engines={json.dumps(finance)}",
    ]
    command += [
        "--set",
        "node=node-a",
        "--set",
        "devices=null",
        "--set",
        "backend=cpu",
        "--set",
        "tools.enabled=false",
    ]
    command += [
        "--set",
        "gateway.image=example.com/l8s-gateway:test",
        "--set",
        "slimImage=example.com/l8s-lemonade:test",
        "--set",
        "clusterDNS.serviceIP=10.96.0.10",
    ]
    command += [
        "--set",
        "gateway.apiServer.cidrs={192.0.2.1/32}",
        "--set",
        "gateway.apiServer.ports={6443}",
    ]
    deployment = subprocess.run(
        [*command, "--show-only", "templates/deployment.yaml"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    config_map = subprocess.run(
        [*command, "--show-only", "templates/configmap.yaml"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    register = literal(deployment[deployment.index("- name: register\n") :], "- |")
    files = {
        name: literal(config_map, f"  {name}: |")
        for name in ("models.txt", "model-0.json")
    }
    return register, files


def registrar(
    tmp_path: pathlib.Path,
    rendered: tuple[str, dict[str, str]],
    served: str,
    call: str,
    mmproj: bool = False,
    revision: str | None = None,
) -> tuple[int, str]:
    """Runs one of the rendered registrar's functions on the model's snapshots under `tmp_path`, as the registrar does.

    Args:
        tmp_path: Holds the snapshots, and the ConfigMap's files in place of /etc/lemonade, as `tmp_path/etc`.
        rendered: From the `rendered` fixture.
        served: The snapshot the model's files last passed in.
        call: The function and its arguments, such as `precheck MODEL tmp_path/etc/model-0.json`.
        mmproj: Whether the model also has a vision projector, `MMPROJ`, pinned to `PINNED`, as a second role.
        revision: The revision pinned for the main role, if any.

    Returns:
        The function's status, and what it printed.
    """
    script, files = rendered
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


def snapshot(tmp_path: pathlib.Path, name: str, content: bytes | None) -> None:
    """Makes a snapshot of the model's repository.

    Args:
        tmp_path: Holds the hub.
        name: The snapshot's directory.
        content: Its file's bytes, or `None` for a snapshot without the file.
    """
    directory = tmp_path / "hub" / REPO / "snapshots" / name
    directory.mkdir(parents=True)
    if content is not None:
        (directory / FILE).write_bytes(content)


def test_a_served_file_that_differs_is_changed_though_another_snapshot_lacks_it(
    tmp_path, rendered
):
    snapshot(tmp_path, "a-served", b"the weights, changed")
    snapshot(tmp_path, "b-older", None)
    status, said = registrar(
        tmp_path, rendered, "a-served", f"precheck {MODEL} {tmp_path}/etc/model-0.json"
    )
    assert status == 2, said
    assert f"l8s: {MODEL} differs from its pins" in said


def test_a_served_file_moved_aside_is_missing_though_another_snapshot_differs(
    tmp_path, rendered
):
    snapshot(tmp_path, "a-served", None)
    snapshot(tmp_path, "b-older", b"the weights, changed")
    status, said = registrar(
        tmp_path, rendered, "a-served", f"precheck {MODEL} {tmp_path}/etc/model-0.json"
    )
    assert status == 3, said
    assert (
        f"l8s: {MODEL}'s main files are missing from {tmp_path}/hub/{REPO}/snapshots/a-served"
        in said
    )


def test_a_served_file_that_matches_its_pin_passes(tmp_path, rendered):
    snapshot(tmp_path, "a-served", PINNED)
    snapshot(tmp_path, "b-older", None)
    status, said = registrar(
        tmp_path, rendered, "a-served", f"precheck {MODEL} {tmp_path}/etc/model-0.json"
    )
    assert status == 0, said


def test_a_changed_projector_is_changed_though_the_main_file_beside_it_is_missing(
    tmp_path, rendered
):
    snapshot(tmp_path, "a-served", None)
    (tmp_path / "hub" / REPO / "snapshots" / "a-served" / MMPROJ).write_bytes(
        b"the projector, changed"
    )
    status, said = registrar(
        tmp_path,
        rendered,
        "a-served",
        f"precheck {MODEL} {tmp_path}/etc/model-0.json",
        mmproj=True,
    )
    assert status == 2, said
    assert f"l8s: {MODEL} differs from its pins" in said


def test_a_model_whose_roles_are_all_only_missing_is_missing(tmp_path, rendered):
    snapshot(tmp_path, "a-served", None)
    status, said = registrar(
        tmp_path,
        rendered,
        "a-served",
        f"precheck {MODEL} {tmp_path}/etc/model-0.json",
        mmproj=True,
    )
    assert status == 3, said
    assert f"l8s: {MODEL}'s mmproj files are missing" in said


def test_a_served_snapshot_gone_whole_is_missing(tmp_path, rendered):
    status, said = registrar(
        tmp_path, rendered, "a-served", f"precheck {MODEL} {tmp_path}/etc/model-0.json"
    )
    assert status == 3, said
    assert (
        f"l8s: {MODEL}'s main files are missing from {tmp_path}/hub/{REPO}/snapshots/a-served"
        in said
    )


def test_a_revision_pin_alone_changes_the_model_s_tag(tmp_path, rendered):
    snapshot(tmp_path, "a-served", PINNED)
    call = f"tag {MODEL} model-0.json"
    _, before = registrar(tmp_path, rendered, "a-served", call, revision="a-served")
    _, after = registrar(tmp_path, rendered, "a-served", call, revision="b-pinned")
    assert before.splitlines()[0] != after.splitlines()[0], (before, after)


def test_a_snapshot_of_another_revision_is_not_the_pinned_one(tmp_path, rendered):
    snapshot(tmp_path, "b-pinned-next", PINNED)
    status, said = registrar(
        tmp_path,
        rendered,
        "a-served",
        f"precheck {MODEL} {tmp_path}/etc/model-0.json",
        revision="a-served",
    )
    assert status == 3, said
    assert (
        f"l8s: {MODEL}'s main files are missing from {tmp_path}/hub/{REPO}/snapshots/a-served"
        in said
    )


def test_the_pinned_revision_s_snapshot_passes(tmp_path, rendered):
    snapshot(tmp_path, "b-pinned-next", PINNED)
    status, said = registrar(
        tmp_path,
        rendered,
        "a-served",
        f"precheck {MODEL} {tmp_path}/etc/model-0.json",
        revision="b-pinned-next",
    )
    assert status == 0, said
    assert (
        tmp_path / "state" / "roots" / MODEL
    ).read_text() == f"main {tmp_path}/hub/{REPO}/snapshots/b-pinned-next\n"


def test_a_pipe_in_a_served_file_s_place_differs_without_being_read(tmp_path, rendered):
    snapshot(tmp_path, "a-served", None)
    os.mkfifo(tmp_path / "hub" / REPO / "snapshots" / "a-served" / FILE)
    status, said = registrar(
        tmp_path, rendered, "a-served", f"precheck {MODEL} {tmp_path}/etc/model-0.json"
    )
    assert status == 2, said
    assert f"{FILE}: FAILED" in said, said
    assert "l8s: a pinned path isn't a regular file, so it isn't read" in said, said


def test_a_pipe_beside_a_changed_file_fails_both_and_the_changed_file_is_still_hashed(
    tmp_path, rendered
):
    snapshot(tmp_path, "a-served", b"the weights, changed")
    served = tmp_path / "hub" / REPO / "snapshots" / "a-served"
    os.mkfifo(served / MMPROJ)
    pins = tmp_path / "etc" / "model-0-main.sha256"
    call = (
        f"printf '%s  %s\\n' {hashlib.sha256(PINNED).hexdigest()} {MMPROJ} >> {pins}; "
        f"cd {served} && pinned_sums {pins} --strict"
    )
    status, said = registrar(tmp_path, rendered, "a-served", call)
    assert status != 0, said
    assert f"{FILE}: FAILED" in said, said
    assert f"{MMPROJ}: FAILED" in said, said
