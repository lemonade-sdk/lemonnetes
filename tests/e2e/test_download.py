"""The download Job: Lemonade takes turns with it only to change builds, reaches nothing itself, can't change its engine builds or models, keeps serving when the Job fails, and doesn't start on a file changed since."""

import concurrent.futures
import copy
import datetime
import json
import pathlib
import socket
import subprocess
import time

import pytest
from conftest import kubectl

pytestmark = pytest.mark.upgrades

CHART = pathlib.Path(__file__).parents[2] / "deploy/chart/lemonnetes"
LEMONADE = "app.kubernetes.io/component=lemonade"
# Flips the lowest bit of a file's last byte, so a second run restores it.
FLIP = "open my $f, '+<', $ARGV[0] or die $!; seek $f, -1, 2; read $f, my $b, 1; seek $f, -1, 2; print $f chr(ord($b) ^ 1)"


def helm(*args: str) -> subprocess.CompletedProcess:
    """Runs helm on the install's release.

    Args:
        args: The command's arguments, after the namespace.

    Returns:
        The finished command, which may have failed.
    """
    return subprocess.run(
        ["helm", "-n", "lemonade", *args], check=False, capture_output=True, text=True
    )


def upgrade_models(
    tmp_path: pathlib.Path, models: list[dict], engines: list[dict] | None = None
) -> subprocess.CompletedProcess:
    """Upgrades the install with these models, keeping its other values.

    Args:
        tmp_path: A directory for the values file.
        models: The models to declare.
        engines: The engines to declare instead of the install's, if given.

    Returns:
        The finished upgrade, which may have failed.
    """
    values = tmp_path / "models.json"
    chosen = {"models": models}
    if engines is not None:
        chosen["engines"] = engines
    values.write_text(json.dumps(chosen))
    return helm(
        "upgrade",
        "lemonade",
        str(CHART),
        "--reset-then-reuse-values",
        "--timeout=10m",
        "-f",
        str(values),
    )


def roll_back(revision: int | None = None) -> None:
    """Rolls the install back and waits for Lemonade.

    Args:
        revision: The revision to return to, or `None` for the one before the latest.
    """
    rolled = helm(
        "rollback",
        "lemonade",
        *([] if revision is None else [str(revision)]),
        "--timeout=10m",
    )
    assert rolled.returncode == 0, rolled.stderr
    kubectl("rollout", "status", "deploy/lemonade", "--timeout=15m")


def started_after_download() -> None:
    """Checks that Lemonade's pod came after the latest download."""
    job = json.loads(kubectl("get", "job", "lemonade-download", "-o", "json"))
    assert job["status"].get("succeeded") == 1, job["status"]
    (pod,) = json.loads(kubectl("get", "pods", "-l", LEMONADE, "-o", "json"))["items"]
    created = datetime.datetime.fromisoformat(pod["metadata"]["creationTimestamp"])
    done = datetime.datetime.fromisoformat(job["status"]["completionTime"])
    assert created >= done, (created, done)


def downloaded(name: str) -> bool:
    """Asks Lemonade whether it has a declared model's files.

    Args:
        name: The model's name in values, which Lemonade registers as `user.<name>`.

    Returns:
        Lemonade's `downloaded` for `user.<name>`, by that ID rather than the name
        `lemonade list` shows, which drops `user.` unless another model has the name.
    """
    model = kubectl(
        "exec",
        "deploy/lemonade",
        "-c",
        "lemonade",
        "--",
        "sh",
        "-c",
        'curl -sf -H "Authorization: Bearer $LEMONADE_API_KEY" '
        f'"http://127.0.0.1:13305/v1/models/user.{name}"',
    )
    return json.loads(model)["downloaded"]


def flip_on_the_volume(path: str) -> None:
    """Flips one bit of a file on the models' volume, from a pod that can write it.

    Args:
        path: The file, where Lemonade's pod mounts the volume.
    """
    image = kubectl(
        "get",
        "deploy/lemonade",
        "-o",
        "jsonpath={.spec.template.spec.containers[0].image}",
    )
    flip = {
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {"name": "lemonade-flip"},
        "spec": {
            "restartPolicy": "Never",
            "securityContext": {
                "runAsNonRoot": True,
                "runAsUser": 10001,
                "seccompProfile": {"type": "RuntimeDefault"},
            },
            "containers": [
                {
                    "name": "flip",
                    "image": image,
                    "command": ["perl", "-e", FLIP, path],
                    "securityContext": {
                        "allowPrivilegeEscalation": False,
                        "capabilities": {"drop": ["ALL"]},
                    },
                    "volumeMounts": [
                        {"name": "data", "mountPath": "/var/lib/lemonade"}
                    ],
                }
            ],
            "volumes": [
                {
                    "name": "data",
                    "persistentVolumeClaim": {"claimName": "lemonade-models"},
                }
            ],
        },
    }
    subprocess.run(
        ["kubectl", "-n", "lemonade", "create", "-f", "-"],
        input=json.dumps(flip),
        check=True,
        capture_output=True,
        text=True,
    )
    kubectl(
        "wait",
        "pod/lemonade-flip",
        "--for=jsonpath={.status.phase}=Succeeded",
        "--timeout=3m",
    )
    kubectl("delete", "pod/lemonade-flip")


@pytest.fixture
def declared() -> list[dict]:
    values = helm("get", "values", "lemonade", "-o", "json")
    return json.loads(values.stdout)["models"]


def test_lemonade_started_after_the_download_job():
    kubectl("rollout", "status", "deploy/lemonade", "--timeout=5m")
    started_after_download()


def test_lemonade_reaches_nothing_outside_the_cluster():
    address = socket.gethostbyname("huggingface.co")
    targets = [
        ["https://huggingface.co"],
        ["--resolve", f"huggingface.co:443:{address}", "https://huggingface.co"],
    ]
    curl = ["kubectl", "-n", "lemonade", "exec", "deploy/lemonade", "-c", "lemonade"]
    curl += ["--", "curl", "-sS", "-m", "10", "-o", "/dev/null"]
    # Both at once, since each blocked attempt waits out curl's 10 s.
    with concurrent.futures.ThreadPoolExecutor(len(targets)) as pool:
        tries = pool.map(
            lambda target: subprocess.run(
                curl + target, check=False, capture_output=True, text=True
            ),
            targets,
        )
        for target, reached in zip(targets, tries, strict=True):
            # curl's codes for a name it couldn't resolve, a refused connection, and a timeout.
            assert reached.returncode in (6, 7, 28), (target, reached)


def lemonade_pod() -> dict:
    """Lemonade's one pod, once it's ready.

    Returns:
        The pod.
    """
    kubectl("rollout", "status", "deploy/lemonade", "--timeout=15m")
    (pod,) = json.loads(kubectl("get", "pods", "-l", LEMONADE, "-o", "json"))["items"]
    return pod


def test_a_wrong_pin_fails_the_upgrade_and_lemonade_keeps_serving(tmp_path, declared):
    revision = json.loads(helm("status", "lemonade", "-o", "json").stdout)["version"]
    before = lemonade_pod()["metadata"]["uid"]
    pinned = declared[0]["checkpoints"]["main"]["files"]
    wrong = copy.deepcopy(declared)
    wrong[0]["checkpoints"]["main"]["files"] = {path: "0" * 64 for path in pinned}
    upgraded = upgrade_models(tmp_path, wrong)
    try:
        assert upgraded.returncode != 0, upgraded.stdout
        assert "pre-upgrade hooks failed" in upgraded.stderr, upgraded.stderr
        failed = kubectl(
            "get",
            "job",
            "lemonade-download",
            "-o",
            'jsonpath={.status.conditions[?(@.type=="Failed")].reason}',
        )
        assert failed == "PodFailurePolicy", failed
        log = kubectl("logs", "job/lemonade-download")
        assert f"{next(iter(pinned))}: FAILED" in log, log
        assert f"l8s: user.{declared[0]['name']} differs from its pins" in log, log
        pod = lemonade_pod()
        assert pod["metadata"]["uid"] == before, (
            "the failed download restarted Lemonade"
        )
        assert downloaded(declared[0]["name"])
    finally:
        roll_back(revision)
    assert lemonade_pod()["metadata"]["uid"] == before


def test_lemonade_can_change_nothing_on_its_volume():
    # Lemonade's one pod, so the files below are the ones it runs.
    lemonade_pod()
    # Found rather than globbed, since an unmatched glob would try a path that doesn't exist and prove nothing.
    found = kubectl(
        "exec",
        "deploy/lemonade",
        "-c",
        "lemonade",
        "--",
        "sh",
        "-c",
        'find "$HOME/.cache/lemonade/bin" -name llama-server;'
        ' find "$HOME/.cache/huggingface/hub" -path "*/snapshots/*" -name "*.gguf"',
    ).split()
    servers = [path for path in found if path.endswith("/llama-server")]
    models = [path for path in found if path.endswith(".gguf")]
    assert servers and models, found
    # Renaming a directory and making another in its place is how a writable parent would get around a read-only child.
    # A new file beside each llama-server shows its mount is read-only even while it runs: Linux refuses to open a
    # running program for writing with "Text file busy" before it checks the mount.
    write = (
        'for file in "$@" "$HOME"/l8s/models; do'
        ' if true >>"$file"; then echo "wrote $file"; fi; done;'
        ' for file in "$@"; do case $file in */llama-server) probe="${file%/*}/l8s-probe";'
        ' if true >"$probe"; then echo "wrote $probe"; fi;; esac; done;'
        ' mv "$HOME/.cache" "$HOME/x" && echo "moved .cache";'
        ' mkdir "$HOME/.cache2" && echo "made .cache2";'
        ' echo probe >"$HOME/.config/probe" && echo "wrote .config"'
    )
    tried = subprocess.run(
        ["kubectl", "-n", "lemonade", "exec", "deploy/lemonade", "-c", "lemonade"]
        + ["--", "sh", "-c", write, "sh", *servers, *models],
        check=False,
        capture_output=True,
        text=True,
    )
    # What protects each llama-server: its owner and mode, the volume's mounts, and whether it runs.
    look = (
        'for file in "$@"; do stat -c "%U %a %n" "$file"; done;'
        ' grep " /var/lib/lemonade" /proc/self/mountinfo;'
        ' for exe in /proc/[0-9]*/exe; do case $(readlink "$exe") in'
        ' */llama-server) echo "running: $(readlink "$exe")";; esac; done'
    )
    looked = subprocess.run(
        ["kubectl", "-n", "lemonade", "exec", "deploy/lemonade", "-c", "lemonade"]
        + ["--", "sh", "-c", look, "sh", *servers],
        check=False,
        capture_output=True,
        text=True,
    )
    evidence = f"stdout:\n{tried.stdout}\nstderr:\n{tried.stderr}\nin the pod:\n{looked.stdout}"
    assert tried.stdout == "", evidence
    refusals = [
        line for line in tried.stderr.splitlines() if "Read-only file system" in line
    ]
    assert any("/l8s-probe:" in line for line in refusals), evidence
    servers_refused = [
        line for line in tried.stderr.splitlines() if "/llama-server:" in line
    ]
    assert servers_refused, evidence
    assert all(
        "Read-only file system" in line or "Text file busy" in line
        for line in servers_refused
    ), evidence
    assert any(".gguf:" in line for line in refusals), evidence
    assert any("/l8s/models:" in line for line in refusals), evidence
    assert any("/.cache" in line and "mv" in line for line in refusals), evidence
    assert any("/.cache2" in line for line in refusals), evidence
    assert any("/.config/probe" in line for line in refusals), evidence


def readiness() -> dict[str, tuple[str, str]]:
    """Each engine's `Ready` condition, as control writes it.

    Returns:
        By the engine's name in values, its status and reason.
    """
    found = {}
    for item in json.loads(kubectl("get", "modeldeployments", "-o", "json"))["items"]:
        engine = item["metadata"]["name"].removeprefix("lemonade-").rsplit("-", 1)[0]
        (ready,) = [
            c
            for c in item.get("status", {}).get("conditions", [])
            if c["type"] == "Ready"
        ] or [{"status": "Unknown", "reason": ""}]
        found[engine] = (ready["status"], ready["reason"])
    return found


def until_ready(want: dict[str, tuple[str, str]], seconds: float = 300) -> None:
    """Waits until each named engine's `Ready` condition is as given.

    Args:
        want: By engine, its status and reason.
        seconds: How long to wait.
    """
    deadline = time.monotonic() + seconds
    while True:
        found = readiness()
        if all(found.get(engine) == ready for engine, ready in want.items()):
            return
        assert time.monotonic() < deadline, (want, found)
        time.sleep(2)


def test_a_changed_file_keeps_only_its_engines_unregistered(tmp_path, declared):
    name = declared[0]["name"]
    pinned = next(iter(declared[0]["checkpoints"]["main"]["files"]))
    listed = kubectl(
        "exec",
        "deploy/lemonade",
        "-c",
        "lemonade",
        "--",
        "sh",
        "-c",
        'curl -sf -H "Authorization: Bearer $LEMONADE_API_KEY" '
        f'"http://127.0.0.1:13305/v1/models/user.{name}/files?include_paths=true"',
    )
    (path,) = [
        file["path"]
        for file in json.loads(listed)["files"]
        if file["path"].endswith(f"/{pinned}")
    ]
    engines = json.loads(helm("get", "values", "lemonade", "-o", "json").stdout)[
        "engines"
    ]
    of_model = [e["name"] for e in engines if e["model"] == name]
    others = [e["name"] for e in engines if e["model"] != name]
    assert of_model and others, engines
    ready = ("True", "EngineReady")
    # Lemonade's pod can't write the file, so it changes as damaged storage could change it.
    flip_on_the_volume(path)
    try:
        kubectl("delete", "pods", "-l", LEMONADE)
        until_ready(
            {e: ("False", "NotRegistered") for e in of_model}
            | {e: ready for e in others}
        )
        log = kubectl("logs", "deploy/lemonade", "-c", "register")
        assert f"{pinned}: FAILED" in log, log
        assert f"l8s: user.{name} differs from its pins" in log, log
    finally:
        # The download Job deletes the file that differs, and downloads it again.
        upgraded = upgrade_models(tmp_path, declared)
        assert upgraded.returncode == 0, upgraded.stderr
    until_ready({e: ready for e in of_model + others})
    checked = kubectl(
        "exec", "deploy/lemonade", "-c", "lemonade", "--", "sha256sum", path
    )
    assert checked.split()[0] == declared[0]["checkpoints"]["main"]["files"][pinned], (
        checked
    )


def registered(name: str) -> bool:
    """Asks Lemonade whether it has registered a declared model.

    Args:
        name: The model's name in values.

    Returns:
        Whether `GET /v1/models/user.<name>` finds it.
    """
    asked = kubectl(
        "exec",
        "deploy/lemonade",
        "-c",
        "lemonade",
        "--",
        "sh",
        "-c",
        'curl -s -o /dev/null -w "%{http_code}" -H "Authorization: Bearer $LEMONADE_API_KEY" '
        f'"http://127.0.0.1:13305/v1/models/user.{name}"',
    )
    return asked == "200"


def test_adding_a_model_downloads_it_and_lemonade_registers_it_without_restarting(
    tmp_path, declared
):
    before = lemonade_pod()["metadata"]["uid"]
    again = {**declared[0], "name": f"{declared[0]['name']}-Again"}
    upgraded = upgrade_models(tmp_path, [*declared, again])
    try:
        assert upgraded.returncode == 0, upgraded.stderr
        deadline = time.monotonic() + 180
        while not registered(again["name"]):
            assert time.monotonic() < deadline, (
                "Lemonade's pod never registered the model"
            )
            time.sleep(2)
        assert downloaded(again["name"])
        assert lemonade_pod()["metadata"]["uid"] == before
    finally:
        roll_back()
    assert lemonade_pod()["metadata"]["uid"] == before
    assert downloaded(declared[0]["name"])
