"""The download Job and updates: Lemonade takes turns with the Job only to change builds, reaches nothing itself, can't change its engine builds or models, keeps serving when the Job fails, and registers, drains, and replaces engines without a restart, dropping no request."""

import concurrent.futures
import copy
import datetime
import json
import os
import pathlib
import re
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request

import pytest
from conftest import Lemonade, Load, ended_as_a_removal_allows, endings, kubectl

pytestmark = pytest.mark.upgrades

CHART = pathlib.Path(__file__).parents[2] / "deploy/chart/lemonnetes"
LEMONADE = "app.kubernetes.io/component=lemonade"
ASIDE = "/var/lib/lemonade/l8s-moved-aside"
# Flips the lowest bit of a file's last byte, so a second run restores it.
FLIP = """
import sys
with open(sys.argv[1], "r+b") as file:
    file.seek(-1, 2)
    last = file.read(1)[0]
    file.seek(-1, 2)
    file.write(bytes([last ^ 1]))
"""
# Touches a file, moves it aside once a reader has held it open for 0.1 s, as the registrar's hash of it does and
# Lemonade's reads of its header don't, through inotify's opens (0x20) and closes (0x10), and puts it back after 15 s.
MOVE_WHILE_HASHED = """
import ctypes, os, select, signal, struct, sys, time
file, aside = sys.argv[1:]
libc = ctypes.CDLL(None, use_errno=True)
signal.alarm(120)
fd = libc.inotify_init1(0)
if fd < 0 or libc.inotify_add_watch(fd, file.encode(), 0x30) < 0:
    raise OSError(ctypes.get_errno(), "inotify")
os.utime(file)
try:
    opened = 0
    while select.select([fd], [], [], 0.1 if opened > 0 else None)[0]:
        events = os.read(fd, 4096)
        while len(events) >= 16:
            _, mask, _, length = struct.unpack("iIII", events[:16])
            opened += 1 if mask & 0x20 else -1
            events = events[16 + length :]
        opened = max(opened, 0)
    os.rename(file, aside)
    signal.alarm(0)
    time.sleep(15)
finally:
    if os.path.lexists(aside):
        os.rename(aside, file)
"""
# Puts a pipe in a file's place for 60 s, then opens it to write, without blocking, and puts the file back.
HOLD_WITH_A_PIPE = """
import os, stat, sys, time
file, aside = sys.argv[1:]
try:
    os.rename(file, aside)
    os.mkfifo(file)
    time.sleep(60)
finally:
    if os.path.lexists(file) and stat.S_ISFIFO(os.lstat(file).st_mode):
        writer = os.open(file, os.O_RDWR)
        os.remove(file)
    if os.path.lexists(aside):
        os.rename(aside, file)
"""
# Moves a repository's snapshot to another commit's name and points its main there, as Hugging Face's main moving
# by a file no pin names leaves the volume.
REPIN = """
import os, sys
repository, revision, older = sys.argv[1:]
os.rename(f"{repository}/snapshots/{revision}", f"{repository}/snapshots/{older}")
with open(f"{repository}/refs/main", "w") as main:
    main.write(older)
"""
# Moves a repository aside whole for 20 s, as the download Job does when its revision pin changes, and puts it back.
MOVE_REPOSITORY = """
import os, sys, time
repository, aside = sys.argv[1:]
os.rename(repository, aside)
try:
    time.sleep(20)
finally:
    os.rename(aside, repository)
"""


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
    tmp_path: pathlib.Path,
    models: list[dict],
    engines: list[dict] | None = None,
    flags: tuple[str, ...] = (),
) -> subprocess.CompletedProcess:
    """Upgrades the install with these models, keeping its other values.

    Args:
        tmp_path: A directory for the values file.
        models: The models to declare.
        engines: The engines to declare instead of the install's, if given.
        flags: More of Helm's flags for the upgrade, such as `--rollback-on-failure`.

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
        *flags,
    )


def l8s_install(tmp_path: pathlib.Path, values: dict) -> subprocess.CompletedProcess:
    """Upgrades the install with `l8s install --values`, as the playbooks do, from this chart.

    Args:
        tmp_path: A directory for the values file.
        values: The values file's settings.

    Returns:
        The finished command, which may have failed.
    """
    path = tmp_path / "l8s-values.json"
    path.write_text(json.dumps(values))
    return subprocess.run(
        ["l8s", "install", "--no-k3s", "--chart", str(CHART), "--values", str(path)],
        check=False,
        capture_output=True,
        text=True,
    )


def release() -> dict:
    """The release, as helm status prints it."""
    return json.loads(helm("status", "lemonade", "-o", "json").stdout)


def serving() -> None:
    """Checks that the release is deployed, and Lemonade ready on it."""
    status = release()["info"]["status"]
    assert status == "deployed", status
    kubectl("rollout", "status", "deploy/lemonade", "--timeout=15m")
    ready = kubectl("get", "deploy/lemonade", "-o", "jsonpath={.status.readyReplicas}")
    assert ready == "1", ready


def on_its_builds() -> None:
    """Checks that the latest download Job succeeded, and that Lemonade serves, on the revision's own engine builds."""
    serving()
    job = json.loads(kubectl("get", "job", "lemonade-download", "-o", "json"))
    assert job["status"].get("succeeded") == 1, job["status"]
    pod = lemonade_pod()
    key = pod["metadata"]["annotations"]["checksum/builds"]
    revision = kubectl(
        "get",
        "deploy/lemonade",
        "-o",
        "jsonpath={.spec.template.metadata.annotations.checksum/builds}",
    )
    assert key == revision, (key, revision)
    (container,) = [c for c in pod["spec"]["containers"] if c["name"] == "lemonade"]
    env = {e["name"]: e.get("value") for e in container["env"]}
    assert env["LEMONADE_CACHE_DIR"] == f"/var/lib/lemonade/builds/{key}", env
    kubectl(
        "exec",
        "deploy/lemonade",
        "-c",
        "lemonade",
        "--",
        "test",
        "-e",
        f"/var/lib/lemonade/builds/{key}/l8s-installed",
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
        'printf "Authorization: Bearer %s\\n" "$LEMONADE_API_KEY" | curl -sf -H @- '
        f'"http://127.0.0.1:13305/v1/models/user.{name}"',
    )
    return json.loads(model)["downloaded"]


def on_the_volume(program: str, *args: str) -> None:
    """Runs a Python program in a pod that can write the models' volume, where Lemonade's pod mounts it.

    Args:
        program: The program's source, which reads `args` from `sys.argv[1:]`.
        args: The program's arguments.
    """
    # The docs fetcher's image, which the cluster has, and which has Python, unlike the slim Lemonade image.
    image = kubectl(
        "get",
        "deploy/lemonade-docs-fetch",
        "-o",
        "jsonpath={.spec.template.spec.containers[0].image}",
    )
    flip = {
        "apiVersion": "v1",
        "kind": "Pod",
        # A name of its own, so one left by a run cut short never stops the next.
        "metadata": {"generateName": "lemonade-on-the-volume-"},
        "spec": {
            "restartPolicy": "Never",
            "securityContext": {
                "runAsNonRoot": True,
                "runAsUser": 10001,
                "seccompProfile": {"type": "RuntimeDefault"},
            },
            "containers": [
                {
                    "name": "on-the-volume",
                    "image": image,
                    "command": ["python3", "-I", "-c", program, *args],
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
    pod = subprocess.run(
        ["kubectl", "-n", "lemonade", "create", "-f", "-", "-o", "name"],
        input=json.dumps(flip),
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()
    try:
        deadline = time.monotonic() + 180
        while (phase := kubectl("get", pod, "-o", "jsonpath={.status.phase}")) not in (
            "Succeeded",
            "Failed",
        ):
            assert time.monotonic() < deadline, f"{pod} is still {phase} after 3 min"
            time.sleep(1)
        assert phase == "Succeeded", kubectl("logs", pod)
    finally:
        kubectl("delete", pod, "--ignore-not-found")


@pytest.fixture
def declared() -> list[dict]:
    values = helm("get", "values", "lemonade", "-o", "json")
    return json.loads(values.stdout)["models"]


@pytest.fixture(scope="module", autouse=True)
def settled() -> None:
    """Upgrades the install once with its own values, so a rollback returns to a revision Helm rendered after a
    download: the install's own revision stops Lemonade again at a rollback, since its hooks were rendered before any
    download had run."""
    upgraded = helm(
        "upgrade",
        "lemonade",
        str(CHART),
        "--reset-then-reuse-values",
        "--timeout=10m",
    )
    assert upgraded.returncode == 0, upgraded.stderr


@pytest.mark.download_upgrade
def test_lemonade_runs_the_engine_builds_the_download_job_installed_under_their_key():
    on_its_builds()


@pytest.mark.download_upgrade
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
    # The rollout can end while the old pod still drains, for up to drainSeconds and the grace after.
    deadline = time.monotonic() + 180
    while True:
        pods = json.loads(kubectl("get", "pods", "-l", LEMONADE, "-o", "json"))["items"]
        if len(pods) == 1:
            return pods[0]
        assert time.monotonic() < deadline, [
            (
                p["metadata"]["name"],
                p["status"].get("phase"),
                p["metadata"].get("deletionTimestamp"),
            )
            for p in pods
        ]
        time.sleep(1)


@pytest.mark.download_upgrade
def test_a_wrong_pin_fails_the_upgrade_lemonade_keeps_serving_and_a_plain_rollback_restores_it(
    tmp_path, declared, gateway, finance_key, settled
):
    revision = release()["version"]
    before = lemonade_pod()["metadata"]["uid"]
    pinned = declared[0]["checkpoints"]["main"]["files"]
    wrong = copy.deepcopy(declared)
    wrong[0]["checkpoints"]["main"]["files"] = {path: "0" * 64 for path in pinned}
    # The served files' own inodes, which the download Job's moves aside and back keep, and a deletion or a
    # replacement doesn't.
    served = [
        "exec",
        "deploy/lemonade",
        "-c",
        "lemonade",
        "--",
        "sh",
        "-c",
        'find "$HOME/.cache/huggingface/hub" -path "*/snapshots/*" -name "*.gguf" -exec stat -c "%i %n" {} +',
    ]
    inodes = kubectl(*served)
    assert inodes, "no served file"
    # The wrong pin renames the model's Model object, which the failed revision never made; Helm 3
    # and Helm 4 before 4.2.0 then fail a rollback with no revision named, as troubleshooting says.
    version = helm("version", "--template", "{{.Version}}").stdout.strip()
    numbers = tuple(
        int(part) for part in version.lstrip("v").split("+")[0].split("-")[0].split(".")
    )
    plain = numbers >= (4, 2, 0)
    rolled = None
    try:
        with Load(
            gateway, finance_key, declared[0]["name"], threads=2, name="wrong-pin"
        ) as load:
            time.sleep(5)
            started = time.monotonic()
            upgraded = upgrade_models(tmp_path, wrong)
            ended = time.monotonic()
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
        assert kubectl(*served) == inodes, (
            "the failed download didn't put back the served files"
        )
        assert_whole(load.between(started, ended), declared[0]["name"])
    finally:
        # As the troubleshooting playbook's first rollback, with no revision named, where Helm can.
        if plain:
            rolled = helm("rollback", "lemonade", "--timeout=10m")
        if rolled is None or rolled.returncode != 0:
            roll_back(revision)
    assert rolled is None or rolled.returncode == 0, rolled.stderr
    kubectl("rollout", "status", "deploy/lemonade", "--timeout=15m")
    previous = helm(
        "get", "values", "lemonade", "--revision", str(revision), "-o", "json"
    )
    assert helm("get", "values", "lemonade", "-o", "json").stdout == previous.stdout
    on_its_builds()
    assert downloaded(declared[0]["name"])
    assert lemonade_pod()["metadata"]["uid"] == before


@pytest.mark.download_upgrade
def test_l8s_install_says_why_a_wrong_pin_failed_and_rolls_back_to_the_last_good_revision(
    tmp_path, declared
):
    revision = release()["version"]
    pinned = declared[0]["checkpoints"]["main"]["files"]
    wrong = copy.deepcopy(declared)
    wrong[0]["checkpoints"]["main"]["files"] = {path: "0" * 64 for path in pinned}
    installed = l8s_install(tmp_path, {"models": wrong})
    try:
        assert installed.returncode != 0, installed.stderr
        assert f"{next(iter(pinned))}: FAILED" in installed.stderr, installed.stderr
        assert re.search(
            rf"rolled lemonade back to revision {revision}\b", installed.stderr
        ), installed.stderr
        serving()
    finally:
        if release()["info"]["status"] != "deployed":
            roll_back(revision)
    on_its_builds()


@pytest.mark.download_upgrade
def test_helm_s_rollback_on_failure_after_a_wrong_pin_ends_deployed_with_lemonade_serving(
    tmp_path, declared
):
    revision = release()["version"]
    pinned = declared[0]["checkpoints"]["main"]["files"]
    wrong = copy.deepcopy(declared)
    wrong[0]["checkpoints"]["main"]["files"] = {path: "0" * 64 for path in pinned}
    upgraded = upgrade_models(tmp_path, wrong, flags=("--rollback-on-failure",))
    try:
        assert upgraded.returncode != 0, upgraded.stdout
        assert "has been rolled back" in upgraded.stderr, upgraded.stderr
        serving()
    finally:
        if release()["info"]["status"] != "deployed":
            roll_back(revision)
    on_its_builds()


@pytest.mark.download_upgrade
def test_l8s_install_refuses_values_that_remove_an_engine_and_changes_nothing(tmp_path):
    values = json.loads(helm("get", "values", "lemonade", "-o", "json").stdout)
    engines = values.get("engines") or []
    if not engines:
        pytest.skip("the install declares no engines to leave out")
    revision = release()["version"]
    refused = l8s_install(tmp_path, {"engines": engines[:-1]})
    assert refused.returncode != 0, refused.stderr
    assert "this upgrade removes" in refused.stderr, refused.stderr
    assert engines[-1]["name"] in refused.stderr, refused.stderr
    assert release()["version"] == revision


@pytest.mark.download_upgrade
def test_l8s_install_rolls_nothing_back_when_helm_makes_no_new_revision(tmp_path):
    # Helm records a revision in a Secret it creates before anything else, and its dry run creates
    # none, so refusing that Secret fails the upgrade before it makes a revision, past the dry run.
    name = "l8s-test-refuse-helm-revisions"
    policy = {
        "apiVersion": "admissionregistration.k8s.io/v1",
        "kind": "ValidatingAdmissionPolicy",
        "metadata": {"name": name},
        "spec": {
            "failurePolicy": "Fail",
            "matchConstraints": {
                "resourceRules": [
                    {
                        "apiGroups": [""],
                        "apiVersions": ["v1"],
                        "operations": ["CREATE"],
                        "resources": ["secrets"],
                    }
                ]
            },
            "validations": [
                {
                    "expression": "!has(object.metadata.labels) || !('owner' in object.metadata.labels) || object.metadata.labels['owner'] != 'helm'",
                    "message": "refused by the test",
                }
            ],
        },
    }
    binding = {
        "apiVersion": "admissionregistration.k8s.io/v1",
        "kind": "ValidatingAdmissionPolicyBinding",
        "metadata": {"name": name},
        "spec": {
            "policyName": name,
            "validationActions": ["Deny"],
            "matchResources": {
                "namespaceSelector": {
                    "matchLabels": {"kubernetes.io/metadata.name": "lemonade"}
                }
            },
        },
    }
    probe = {
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {"name": f"{name}-probe", "labels": {"owner": "helm"}},
    }
    # By number, not count: past its history limit Helm deletes the oldest revision before making one.
    revision = release()["version"]
    subprocess.run(
        ["kubectl", "apply", "-f", "-"],
        input=json.dumps(
            {"apiVersion": "v1", "kind": "List", "items": [policy, binding]}
        ),
        check=True,
        capture_output=True,
        text=True,
    )
    try:
        # Until the API server enforces the new policy.
        for _ in range(30):
            probed = subprocess.run(
                ["kubectl", "-n", "lemonade", "create", "--dry-run=server", "-f", "-"],
                input=json.dumps(probe),
                check=False,
                capture_output=True,
                text=True,
            )
            if "refused by the test" in probed.stderr:
                break
            time.sleep(1)
        else:
            pytest.fail(f"the policy refused nothing: {probed.stderr}")
        installed = l8s_install(tmp_path, {})
        assert installed.returncode != 0, installed.stderr
        assert "refused by the test" in installed.stderr, installed.stderr
        assert "Helm made no new revision" in installed.stderr, installed.stderr
        assert "rolling lemonade back" not in installed.stderr, installed.stderr
        assert release()["version"] == revision, (revision, release()["version"])
    finally:
        subprocess.run(
            [
                "kubectl",
                "delete",
                "validatingadmissionpolicybinding,validatingadmissionpolicy",
                name,
            ],
            check=True,
            capture_output=True,
            text=True,
        )
    serving()


@pytest.mark.download_upgrade
def test_l8s_models_add_rolls_nothing_back_while_another_upgrade_holds_the_release():
    # A download Job no node can schedule holds the other upgrade in its pre-upgrade hooks, with
    # its revision pending, until its timeout. l8s's check before it changes anything finds the
    # release pending, and says how to free it unless that other command still runs.
    revision = release()["version"]
    holder = subprocess.Popen(
        [
            "helm",
            "-n",
            "lemonade",
            "upgrade",
            "lemonade",
            str(CHART),
            "--reset-then-reuse-values",
            "--set",
            "resources.requests.memory=1000Gi",
            "--timeout=2m",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        for _ in range(60):
            if release()["info"]["status"] == "pending-upgrade":
                break
            time.sleep(1)
        else:
            pytest.fail(
                f"the other upgrade never held the release: {release()['info']}"
            )
        added = subprocess.run(
            ["l8s", "models", "add", "--chart", str(CHART), "Qwen3-0.6B-GGUF"],
            check=False,
            capture_output=True,
            text=True,
        )
        assert added.returncode != 0, added.stderr
        assert (
            "Helm holds release lemonade in lemonade as pending-upgrade" in added.stderr
        ), added.stderr
        assert (
            "Unless another l8s install or helm command is running on it now"
            in added.stderr
        )
        assert (
            f"helm rollback lemonade {revision} --namespace lemonade" in added.stderr
        ), added.stderr
        assert "rolling lemonade back" not in added.stderr, added.stderr
        held = release()
        assert held["version"] == revision + 1, (revision, held["version"])
        assert held["info"]["status"] == "pending-upgrade", held["info"]
    finally:
        holder.wait(timeout=300)
    roll_back(revision)
    serving()


@pytest.mark.download_upgrade
@pytest.mark.skipif(
    sys.platform == "win32",
    reason="l8s.exe runs helm.exe alone, and the helm in between needs a shell; the pending and no-revision tests cover recover there",
)
def test_l8s_rolls_nothing_back_when_another_upgrade_starts_after_it_and_fails_first(
    tmp_path,
):
    # helm, as l8s finds it on PATH, starts another upgrade just before l8s's own, which Helm then
    # refuses, and returns only once the other has failed on a download Job no node can schedule,
    # so that one's failed revision is the newest when l8s looks.
    real = shutil.which("helm")
    assert real, "helm isn't on PATH"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    shim = bin_dir / "helm"
    shim.write_text(
        f"""#!/usr/bin/env bash
case " $* " in
  *" upgrade "*" --dry-run"*) ;;
  *" upgrade "*)
    if [ ! -e {tmp_path}/raced ]; then
      touch {tmp_path}/raced
      {real} -n lemonade upgrade lemonade {CHART} --reset-then-reuse-values --set resources.requests.memory=1000Gi \\
        --timeout=40s > {tmp_path}/other.log 2>&1 &
      other=$!
      timeout 120 sh -c 'until "$0" -n lemonade status lemonade -o json | grep -q "\\"status\\":\\"pending-upgrade\\""; do sleep 1; done' {real} ||
        {{ echo "the other upgrade never held the release" >&2; exit 1; }}
      {real} "$@"
      code=$?
      wait "$other"
      exit "$code"
    fi
    ;;
esac
exec {real} "$@"
"""
    )
    shim.chmod(0o755)
    revision = release()["version"]
    added = subprocess.run(
        ["l8s", "models", "add", "--chart", str(CHART), "Qwen3-0.6B-GGUF"],
        check=False,
        capture_output=True,
        text=True,
        env={**os.environ, "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}"},
    )
    assert (tmp_path / "raced").exists(), added.stderr
    assert added.returncode != 0, added.stderr
    assert "another operation" in added.stderr, added.stderr
    assert "Helm made no new revision" in added.stderr, added.stderr
    assert "rolling lemonade back" not in added.stderr, added.stderr
    other = release()
    assert other["version"] == revision + 1, (revision, other["version"])
    assert other["info"]["status"] == "failed", other["info"]
    roll_back(revision)
    serving()


@pytest.mark.download_upgrade
@pytest.mark.skipif(
    sys.platform == "win32",
    reason="l8s.exe runs helm.exe alone, and the helm in between needs a shell; the table test covers the decision there",
)
def test_l8s_rolls_nothing_back_when_another_operator_s_revision_follows_its_failed_one(
    tmp_path, declared
):
    # helm, as l8s finds it on PATH, has another operator roll the release back as l8s first reads its
    # history after its own upgrade failed, so a newer revision follows the failed one. l8s reads it
    # before its upgrade too, to count what the download adds, so the operator waits for the upgrade.
    revision = release()["version"]
    real = shutil.which("helm")
    assert real, "helm isn't on PATH"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    shim = bin_dir / "helm"
    shim.write_text(
        f"""#!/usr/bin/env bash
case " $* " in
  *" upgrade "*" --dry-run"*) ;;
  *" upgrade "*) touch {tmp_path}/upgraded ;;
  *" history "*)
    if [ -e {tmp_path}/upgraded ] && [ ! -e {tmp_path}/raced ]; then
      touch {tmp_path}/raced
      {real} -n lemonade rollback lemonade {revision} --timeout=10m > {tmp_path}/other.log 2>&1 ||
        {{ cat {tmp_path}/other.log >&2; exit 1; }}
    fi
    ;;
esac
exec {real} "$@"
"""
    )
    shim.chmod(0o755)
    pinned = declared[0]["checkpoints"]["main"]["files"]
    wrong = copy.deepcopy(declared)
    wrong[0]["checkpoints"]["main"]["files"] = {path: "0" * 64 for path in pinned}
    path = tmp_path / "l8s-values.json"
    path.write_text(json.dumps({"models": wrong}))
    installed = subprocess.run(
        ["l8s", "install", "--no-k3s", "--chart", str(CHART), "--values", str(path)],
        check=False,
        capture_output=True,
        text=True,
        env={**os.environ, "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}"},
    )
    assert (tmp_path / "raced").exists(), installed.stderr
    assert installed.returncode != 0, installed.stderr
    assert (
        f"Helm's revision {revision + 1} failed, but another operation has since made revision {revision + 2}"
        in installed.stderr
    ), installed.stderr
    assert "rolling lemonade back" not in installed.stderr, installed.stderr
    after = release()
    assert after["version"] == revision + 2, (revision, after["version"])
    assert after["info"]["status"] == "deployed", after["info"]
    serving()


@pytest.mark.download_upgrade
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
        # The builds the download Job installed under this revision's key, which Lemonade runs.
        'find "$LEMONADE_CACHE_DIR/bin" -name llama-server;'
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
    assert any(f"running: {server}" in looked.stdout for server in servers), evidence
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


@pytest.mark.download_files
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
    on_the_volume(FLIP, path)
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


@pytest.mark.download_change
def test_a_revision_pin_downloads_its_snapshot_over_another_commit_s_with_the_same_files(
    tmp_path, declared
):
    files = declared[0]["checkpoints"]["main"]["files"]
    pinned = next(iter(files))
    listed = kubectl(
        "exec",
        "deploy/lemonade",
        "-c",
        "lemonade",
        "--",
        "sh",
        "-c",
        'printf "Authorization: Bearer %s\\n" "$LEMONADE_API_KEY" | curl -sf -H @- '
        f'"http://127.0.0.1:13305/v1/models/user.{declared[0]["name"]}/files?include_paths=true"',
    )
    (path,) = [
        file["path"]
        for file in json.loads(listed)["files"]
        if file["path"].endswith(f"/{pinned}")
    ]
    repository, revision = path.removesuffix(f"/{pinned}").split("/snapshots/")
    older = "1" * 40
    # The same files under an older commit, as the volume holds them once Hugging Face's main moves by a file no pin names.
    on_the_volume(REPIN, repository, revision, older)
    pinning = copy.deepcopy(declared)
    pinning[0]["checkpoints"]["main"]["revision"] = revision
    engines = json.loads(helm("get", "values", "lemonade", "-o", "json").stdout)[
        "engines"
    ]
    try:
        upgraded = upgrade_models(tmp_path, pinning)
        assert upgraded.returncode == 0, upgraded.stderr
        checked = kubectl(
            "exec", "deploy/lemonade", "-c", "lemonade", "--", "sha256sum", path
        )
        assert checked.split()[0] == files[pinned], checked
    finally:
        roll_back()
    until_ready({e["name"]: ("True", "EngineReady") for e in engines})


def lemonade_ready() -> bool:
    """Whether Lemonade's pod is ready, as its Service's endpoints follow it."""
    (pod,) = json.loads(kubectl("get", "pods", "-l", LEMONADE, "-o", "json"))["items"]
    return any(
        c["type"] == "Ready" and c["status"] == "True"
        for c in pod["status"].get("conditions", [])
    )


def pinned_path(model: dict) -> str:
    """The path Lemonade resolves a declared model's first pinned main file to.

    Args:
        model: The model, as values declare it.

    Returns:
        The file's path in Lemonade's pod.
    """
    name = model["name"]
    pinned = next(iter(model["checkpoints"]["main"]["files"]))
    listed = kubectl(
        "exec",
        "deploy/lemonade",
        "-c",
        "lemonade",
        "--",
        "sh",
        "-c",
        'printf "Authorization: Bearer %s\\n" "$LEMONADE_API_KEY" | curl -sf -H @- '
        f'"http://127.0.0.1:13305/v1/models/user.{name}/files?include_paths=true"',
    )
    (path,) = [
        file["path"]
        for file in json.loads(listed)["files"]
        if file["path"].endswith(f"/{pinned}")
    ]
    return path


@pytest.mark.download_files
def test_a_file_changed_while_lemonade_serves_takes_it_out_of_rotation_until_it_matches_again(
    declared,
):
    name = declared[0]["name"]
    path = pinned_path(declared[0])
    before = lemonade_pod()["metadata"]["uid"]
    # Checked once already: Lemonade serves the model's engines.
    assert lemonade_ready()
    on_the_volume(FLIP, path)
    try:
        deadline = time.monotonic() + 120
        while lemonade_ready():
            assert time.monotonic() < deadline, (
                "Lemonade stayed in rotation with a file that differs from its pin"
            )
            time.sleep(1)
        # The pod goes unready as the registrar starts to unload the engines, and it logs this once they have.
        said = f"l8s: user.{name}'s files changed since their check"
        deadline = time.monotonic() + 60
        while said not in (log := kubectl("logs", "deploy/lemonade", "-c", "register")):
            assert time.monotonic() < deadline, log
            time.sleep(1)
    finally:
        # A second flip restores the file, and its check passes again.
        on_the_volume(FLIP, path)
    deadline = time.monotonic() + 120
    while not lemonade_ready():
        assert time.monotonic() < deadline, "Lemonade never came back into rotation"
        time.sleep(1)
    pod = json.loads(kubectl("get", "pods", "-l", LEMONADE, "-o", "json"))["items"][0]
    assert pod["metadata"]["uid"] == before, "Lemonade restarted"


def serving_loaded(name: str) -> None:
    """Waits until Lemonade serves a declared model's engines, then loads each of them.

    Args:
        name: The model's name in values.
    """
    serving()
    until_ready(
        {
            e["name"]: ("True", "EngineReady")
            for e in values()["engines"]
            if e["model"] == name
        }
    )
    # A load that fails while a file is gone can evict every engine Lemonade holds, so each starts loaded.
    kubectl(
        "exec",
        "deploy/lemonade",
        "-c",
        "lemonade",
        "--",
        "sh",
        "-c",
        f"awk '$3 == \"user.{name}\" {{ print $1 }}' /etc/lemonade/engines.txt | while read -r engine; do "
        'curl -sf -o /dev/null -H "Authorization: Bearer $LEMONADE_API_KEY" -H "Content-Type: application/json" '
        '-d "{\\"model_name\\": \\"$engine\\"}" http://127.0.0.1:13305/api/v1/load || exit 1; done',
    )


@pytest.mark.download_files
def test_a_served_repository_moved_aside_whole_keeps_its_engines_serving(
    declared, gateway, finance_key
):
    name = declared[0]["name"]
    serving_loaded(name)
    snapshot = pinned_path(declared[0]).rsplit("/", 1)[0]
    before = lemonade_pod()["metadata"]["uid"]
    missing = f"l8s: user.{name}'s main files are missing from {snapshot}"
    unloaded = f"l8s: user.{name}'s files changed since their check"
    log = kubectl("logs", "deploy/lemonade", "-c", "register")
    with Load(gateway, finance_key, name, threads=2, name="repository-aside") as load:
        started = time.monotonic()
        on_the_volume(MOVE_REPOSITORY, snapshot.split("/snapshots/")[0], ASIDE)
        ended = time.monotonic()
    after = kubectl("logs", "deploy/lemonade", "-c", "register")
    assert after.count(missing) > log.count(missing), after
    assert after.count(unloaded) == log.count(unloaded), after
    assert_whole(load.between(started, ended), name)
    assert lemonade_pod()["metadata"]["uid"] == before, "Lemonade restarted"


@pytest.mark.download_files
def test_a_served_file_gone_between_the_registrar_s_two_checks_keeps_its_engines_serving(
    declared, gateway, finance_key
):
    name = declared[0]["name"]
    pinned = next(iter(declared[0]["checkpoints"]["main"]["files"]))
    serving_loaded(name)
    path = pinned_path(declared[0])
    before = lemonade_pod()["metadata"]["uid"]
    gone = f"l8s: user.{name}'s main files are but its pins list {pinned}"
    unloaded = f"l8s: user.{name}'s files changed since their check"
    log = kubectl("logs", "deploy/lemonade", "-c", "register")
    # Moved aside while the registrar hashes it in its check of the snapshot, the file is gone by its check of the
    # files Lemonade resolves, as when the download Job moves it aside between the two.
    with Load(gateway, finance_key, name, threads=2, name="moved-aside") as load:
        started = time.monotonic()
        on_the_volume(MOVE_WHILE_HASHED, path, ASIDE)
        ended = time.monotonic()
    after = kubectl("logs", "deploy/lemonade", "-c", "register")
    assert after.count(gone) > log.count(gone), after
    assert after.count(unloaded) == log.count(unloaded), after
    assert_whole(load.between(started, ended), name)
    assert lemonade_pod()["metadata"]["uid"] == before, "Lemonade restarted"


@pytest.mark.download_files
def test_the_registrar_asks_lemonade_again_when_a_call_goes_unanswered(declared):
    serving()
    until_ready(
        {
            e["name"]: ("True", "EngineReady")
            for e in values()["engines"]
            if e["model"] == declared[0]["name"]
        }
    )
    path = pinned_path(declared[0])
    said = "l8s: Lemonade didn't answer in 30 s, so the next pass asks again"
    log = kubectl("logs", "deploy/lemonade", "-c", "register")
    # Lemonade reads each model file's header to list its models, so a pipe in the file's place holds every such
    # call unanswered, until something opens the pipe to write, as this does after 60 s, before it puts the file back.
    on_the_volume(HOLD_WITH_A_PIPE, path, ASIDE)
    after = kubectl("logs", "deploy/lemonade", "-c", "register")
    assert after.count(said) > log.count(said), after
    deadline = time.monotonic() + 120
    while not lemonade_ready():
        assert time.monotonic() < deadline, "Lemonade didn't come back into rotation"
        time.sleep(1)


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
        'printf "Authorization: Bearer %s\\n" "$LEMONADE_API_KEY" | curl -s -o /dev/null -w "%{http_code}" -H @- '
        f'"http://127.0.0.1:13305/v1/models/user.{name}"',
    )
    return asked == "200"


def until_registered_as(name: str, checkpoint: str, seconds: float = 300) -> None:
    """Waits until Lemonade's registration of a declared model names a checkpoint and has its files.

    The registrar replaces a registration whose checkpoint changed by deleting it and importing it again, once the
    ConfigMap's change reaches its pod, so until then the old checkpoint shows, and between the two, none.

    Args:
        name: The model's name in values.
        checkpoint: The checkpoint the registration must name.
        seconds: How long to wait.
    """
    deadline = time.monotonic() + seconds
    while True:
        answer = kubectl(
            "exec",
            "deploy/lemonade",
            "-c",
            "lemonade",
            "--",
            "sh",
            "-c",
            'printf "Authorization: Bearer %s\\n" "$LEMONADE_API_KEY" | curl -s -w "\\n%{http_code}" -H @- '
            f'"http://127.0.0.1:13305/v1/models/user.{name}"',
        )
        body, _, status = answer.rpartition("\n")
        model = json.loads(body) if status == "200" else {}
        if (
            model.get("checkpoints", {}).get("main") == checkpoint
            and model["downloaded"]
        ):
            return
        assert time.monotonic() < deadline, (checkpoint, status, body)
        time.sleep(1)


@pytest.mark.download_change
def test_adding_a_model_downloads_it_and_lemonade_registers_it_without_restarting(
    tmp_path, declared, settled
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


@pytest.mark.download_change
def test_an_offline_an_older_lemonade_saved_on_the_volume_doesnt_stop_the_download(
    tmp_path, declared, settled
):
    # Where an older chart's Lemonade saved its settings, and the download Job's Lemonade would load them over its own.
    saved = "/var/lib/lemonade/.config/lemonade/config.json"
    on_the_volume(
        "import pathlib, sys; path = pathlib.Path(sys.argv[1]); path.parent.mkdir(parents=True, exist_ok=True); "
        "path.write_text(sys.argv[2])",
        saved,
        '{"offline": true}',
    )
    # A file no test downloads, so the Job's Lemonade must download it, which offline refuses.
    uncached = {
        "name": "jina-reranker-v1-tiny-en-Q2_K",
        "recipe": "llamacpp",
        "weightsMiB": 31,
        "kvCacheKiBPerToken": 0,
        "computeKiBPerToken": 26,
        "kvCacheMiBPerSlot": 1,
        "labels": ["reranking"],
        "checkpoints": {
            "main": {
                "checkpoint": "mradermacher/jina-reranker-v1-tiny-en-GGUF:Q2_K",
                "files": {
                    "jina-reranker-v1-tiny-en.Q2_K.gguf": "55f60f0b5ac52de4e2a6e291111a41733bc5bcd613bfa27b7acf948fe7558bcb"
                },
            }
        },
    }
    upgraded = upgrade_models(tmp_path, [*declared, uncached])
    try:
        assert upgraded.returncode == 0, upgraded.stderr
        deadline = time.monotonic() + 180
        while not registered(uncached["name"]):
            assert time.monotonic() < deadline, (
                "Lemonade's pod never registered the model"
            )
            time.sleep(2)
        assert downloaded(uncached["name"])
    finally:
        on_the_volume(
            "import pathlib, sys\nfor path in sys.argv[1:]:\n    pathlib.Path(path).unlink(missing_ok=True)",
            saved,
            f"{saved}.serving",
        )
        roll_back()
    assert downloaded(declared[0]["name"])


@pytest.mark.download_change
def test_a_changed_checkpoint_under_a_declared_name_registers_again_without_a_restart_and_back_at_the_rollback(
    tmp_path, declared, settled
):
    # The same file, named in full, as a catalog entry's checkpoint may change between Lemonade releases.
    repo, variant = declared[0]["checkpoints"]["main"]["checkpoint"].split(":")
    (path,) = declared[0]["checkpoints"]["main"]["files"]
    assert path != variant, path
    changed = copy.deepcopy(declared)
    changed[0]["checkpoints"]["main"]["checkpoint"] = f"{repo}:{path}"
    before = lemonade_pod()["metadata"]["uid"]
    engines = [
        e["name"]
        for e in json.loads(helm("get", "values", "lemonade", "-o", "json").stdout)[
            "engines"
        ]
        if e["model"] == declared[0]["name"]
    ]
    ready = {e: ("True", "EngineReady") for e in engines}
    upgraded = upgrade_models(tmp_path, changed)
    try:
        assert upgraded.returncode == 0, upgraded.stderr
        until_ready(ready)
        until_registered_as(declared[0]["name"], f"{repo}:{path}")
        log = kubectl("logs", "job/lemonade-download")
        assert f"Deleting model: user.{declared[0]['name']}" in log, log
        assert lemonade_pod()["metadata"]["uid"] == before, "Lemonade restarted"
    finally:
        roll_back()
    until_ready(ready)
    until_registered_as(declared[0]["name"], f"{repo}:{variant}")
    assert lemonade_pod()["metadata"]["uid"] == before, "Lemonade restarted"


@pytest.fixture(scope="module")
def gateway(pytestconfig: pytest.Config) -> Lemonade:
    url = pytestconfig.getoption("--gateway")
    ca = os.environ.get("GATEWAY_CA")
    if not url or not ca:
        raise pytest.UsageError(
            "run with --gateway URL and GATEWAY_CA: the updates' tests load the install through the gateway"
        )
    return Lemonade(url, "", ca)


@pytest.fixture(scope="module")
def finance_key() -> str:
    key = os.environ.get("KEY_FINANCE")
    if not key:
        raise pytest.UsageError("set KEY_FINANCE to a key of label finance")
    return key


@pytest.fixture(scope="module")
def legal_key() -> str:
    key = os.environ.get("KEY_LEGAL")
    if not key:
        raise pytest.UsageError("set KEY_LEGAL to a key of label legal")
    return key


def stopped_since(when: datetime.datetime) -> list[str]:
    """Events of the stop Job, which Helm deletes once it succeeds, since `when`.

    Args:
        when: An aware time.

    Returns:
        Each event's reason and message.
    """
    events = json.loads(
        kubectl(
            "get",
            "events",
            "--field-selector",
            "involvedObject.kind=Job,involvedObject.name=lemonade-stop",
            "-o",
            "json",
        )
    )["items"]
    return [
        f"{e['reason']}: {e['message']}"
        for e in events
        if datetime.datetime.fromisoformat(
            e.get("lastTimestamp")
            or e.get("eventTime")
            or e["metadata"]["creationTimestamp"]
        )
        >= when
    ]


def values() -> dict:
    """The install's values, as Helm keeps them."""
    return json.loads(helm("get", "values", "lemonade", "-o", "json").stdout)


def asked(gateway: Lemonade, key: str, model: str, *, seconds: float = 300) -> float:
    """Asks `model` once through the gateway, as an app would, and waits for its answer.

    Args:
        gateway: The gateway.
        key: The key to ask with.
        model: The model to ask.
        seconds: The longest the gateway may hold the request, and Lemonade answer it.

    Returns:
        How long the answer took, in seconds.
    """
    started = time.monotonic()
    status, answer, _ = gateway.call(
        "/v1/chat/completions",
        {
            "model": model,
            "messages": [{"role": "user", "content": "Say yes."}],
            "max_tokens": 8,
            "enable_thinking": False,
        },
        key=key,
        timeout=seconds,
    )
    if status == 503 and isinstance(answer, dict):
        # A new engine registers once Kubernetes gives Lemonade's pod its memory, which a node short of it defers.
        resizing = [
            c
            for pod in json.loads(kubectl("get", "pods", "-l", LEMONADE, "-o", "json"))[
                "items"
            ]
            for c in pod["status"].get("conditions", [])
            if c["type"].startswith("PodResize")
        ]
        assert not resizing, (answer, resizing)
    assert status == 200, answer
    return time.monotonic() - started


def assert_whole(answered: list, model: str) -> None:
    """Checks that every request to `model` in a window was whole.

    Args:
        answered: From `Load.between`.
        model: The model the requests asked.
    """
    counted = endings(answered)
    assert answered and counted == {"whole": len(answered)}, (
        model,
        counted,
        [a for a in answered if a.ending != "whole"][:5],
    )


@pytest.mark.download_change
def test_adding_a_model_and_an_engine_restarts_nothing_and_drops_no_request(
    tmp_path, gateway, finance_key, legal_key, settled
):
    installed = values()
    revision = json.loads(helm("status", "lemonade", "-o", "json").stdout)["version"]
    model = installed["models"][0]
    before = lemonade_pod()["metadata"]["uid"]
    again = {**model, "name": f"{model['name']}-Again"}
    e2 = {"name": "e2", "model": again["name"], "tags": ["finance"], "ctxSize": 2048}
    e3 = {"name": "e3", "model": model["name"], "tags": ["legal"], "ctxSize": 2048}
    since = datetime.datetime.now(datetime.UTC)
    try:
        with Load(gateway, finance_key, model["name"], threads=4, name="add") as load:
            time.sleep(5)
            started = time.monotonic()
            added = upgrade_models(
                tmp_path, [*installed["models"], again], [*installed["engines"], e2]
            )
            assert added.returncode == 0, added.stderr
            first = time.monotonic() - started
            print(f"adding a model and an engine took {first:.1f} s")
            print(
                f"e2 answered {asked(gateway, finance_key, again['name']):.1f} s later"
            )
            started_second = time.monotonic()
            added = upgrade_models(
                tmp_path,
                [*installed["models"], again],
                [*installed["engines"], e2, e3],
            )
            assert added.returncode == 0, added.stderr
            print(f"adding an engine took {time.monotonic() - started_second:.1f} s")
            print(f"e3 answered {asked(gateway, legal_key, model['name']):.1f} s later")
            ended = time.monotonic()
        window = load.between(started, ended)
        assert_whole(window, model["name"])
        longest = max(a.first_event - a.started for a in window)
        print(f"the longest wait to a first event was {longest:.1f} s")
        assert lemonade_pod()["metadata"]["uid"] == before, "Lemonade restarted"
        assert not stopped_since(since), "a stop Job ran"
    finally:
        roll_back(revision)


# An answer not streamed gets 600 s, from Lemonade's global_timeout and the gateway's headers timeout. llama.cpp's
# t_max_predict_ms ends its generation at half that, timed from its first token, however slow the runner, so a runner
# slower than its short stream measured can't run it past either.
UNSTREAMED_MS = 300_000
# How many tokens each answer of a chain is, so a chain ends soon after the change it spans.
LINK_TOKENS = 96


def long_answer(
    gateway: Lemonade,
    key: str,
    model: str,
    stream: bool,
    tokens: int = 3000,
    times: list[float] | None = None,
) -> dict:
    """Asks for a long answer, as an open answer during an upgrade.

    Args:
        gateway: The gateway.
        key: The key to ask with.
        model: The model to ask.
        stream: Whether to stream it.
        tokens: How many tokens it is, or, not streamed, at most, by `UNSTREAMED_MS`.
        times: For a stream, gets when each of its events arrived, as they arrive.

    Returns:
        The status, the error code if any, and for a stream, whether it ended whole and when.
    """
    body = {
        "model": model,
        "messages": [{"role": "user", "content": "Write a long story."}],
        "max_tokens": tokens,
        "ignore_eos": True,
        "enable_thinking": False,
        "stream": stream,
    }
    if not stream:
        body["t_max_predict_ms"] = UNSTREAMED_MS
    request = gateway.request("/v1/chat/completions", body, key=key)
    if not stream:
        status, _, answer = gateway.send(request, timeout=900)
        answered = json.loads(answer or b"{}")
        return {
            "status": status,
            "whole": status == 200
            and bool(choices := answered.get("choices"))
            and all(c.get("finish_reason") for c in choices),
            "code": answered.get("error", {}).get("code"),
            "answer": answered,
            "ended": time.monotonic(),
        }
    finished = done = False
    try:
        opened = urllib.request.urlopen(request, timeout=900, context=gateway.context)
    except urllib.error.HTTPError as refused:
        return {
            "status": refused.code,
            "code": json.loads(refused.read() or b"{}").get("error", {}).get("code"),
            "whole": False,
            "ended": time.monotonic(),
        }
    with opened as answer:
        for line in answer:
            event = line.removeprefix(b"data: ").strip()
            if not line.startswith(b"data: "):
                continue
            if event == b"[DONE]":
                done = True
                continue
            if times is not None:
                times.append(time.monotonic())
            finished |= any(
                c.get("finish_reason") for c in json.loads(event).get("choices", [])
            )
        return {
            "status": answer.status,
            "code": None,
            "whole": finished and done,
            "ended": time.monotonic(),
        }


# How long a long answer holds its connection open: past the upgrade or rollback that changes its engine, 49 s on the
# slowest runner measured, with margin, and well inside the gateway's headers timeout for an answer not streamed.
HOLD_SECONDS = 120


def held_tokens(
    gateway: Lemonade, key: str, model: str, answers: int
) -> tuple[float, int]:
    """Measures an engine's rate on a short stream, and sizes each of `answers` long answers, which share the engine, to
    hold its connection for `HOLD_SECONDS`.

    Args:
        gateway: The gateway.
        key: The key to ask with.
        model: The model to ask.
        answers: How many long answers the engine serves at once.

    Returns:
        The rate in tokens a second, and the tokens each long answer takes at its share of it, at most 1,500.
    """
    times = []
    long_answer(gateway, key, model, True, 64, times)
    rate = (len(times) - 1) / (times[-1] - times[0])
    return rate, min(1500, int(rate / answers * HOLD_SECONDS))


def chained(
    gateway: Lemonade, key: str, model: str, stream: bool, until: threading.Event
) -> list[dict]:
    """Asks for one answer after another, each `LINK_TOKENS` long, until `until` is set, so one is open whenever a
    change comes.

    Args:
        gateway: The gateway.
        key: The key to ask with.
        model: The model to ask.
        stream: Whether to stream them.
        until: Set once the change has happened.

    Returns:
        Each answer, as `long_answer` gives it, with when it was asked.
    """
    answered = []
    while not until.is_set():
        started = time.monotonic()
        answer = long_answer(gateway, key, model, stream, LINK_TOKENS)
        answered.append({**answer, "started": started})
    return answered


def loaded(model_name: str) -> bool:
    """Whether Lemonade has an engine loaded, by its registration's name."""
    health = kubectl(
        "exec",
        "deploy/lemonade",
        "-c",
        "lemonade",
        "--",
        "sh",
        "-c",
        'curl -sf -H "Authorization: Bearer $LEMONADE_API_KEY" http://127.0.0.1:13305/api/v1/health',
    )
    return any(
        m["model_name"].removeprefix("user.") == model_name
        for m in json.loads(health)["all_models_loaded"]
    )


@pytest.mark.download_removal
# Past the long answers' own 900 s timeout.
@pytest.mark.timeout(960, method="thread")
def test_removing_an_engine_waits_for_its_answers(
    tmp_path, gateway, finance_key, legal_key, settled
):
    installed = values()
    revision = json.loads(helm("status", "lemonade", "-o", "json").stdout)["version"]
    model = installed["models"][0]["name"]
    before = lemonade_pod()["metadata"]["uid"]
    e3 = {"name": "e3", "model": model, "tags": ["legal"], "ctxSize": 4096}
    try:
        added = upgrade_models(
            tmp_path, installed["models"], [*installed["engines"], e3]
        )
        assert added.returncode == 0, added.stderr
        asked(gateway, legal_key, model)
        (removed,) = [
            item["metadata"]["name"]
            for item in json.loads(kubectl("get", "modeldeployments", "-o", "json"))[
                "items"
            ]
            if item["spec"]["trustedFor"] == ["legal"]
        ]
        removing = threading.Event()
        with (
            Load(gateway, finance_key, model, threads=4, name="remove") as load,
            concurrent.futures.ThreadPoolExecutor(5) as pool,
        ):
            try:
                # Two chains of each kind, half a link apart, so one of each is open when the deployment goes.
                chains = {True: [], False: []}
                for _ in range(2):
                    for stream, futures in chains.items():
                        futures.append(
                            pool.submit(
                                chained, gateway, legal_key, model, stream, removing
                            )
                        )
                    time.sleep(2)
                started = present = time.monotonic()
                upgrading = pool.submit(
                    upgrade_models, tmp_path, installed["models"], installed["engines"]
                )
                while True:
                    looked = time.monotonic()
                    if not kubectl(
                        "get",
                        "modeldeployments",
                        "--ignore-not-found",
                        "-o",
                        "name",
                        removed,
                    ):
                        break
                    present = looked
                    assert not upgrading.done(), upgrading.result().stderr
                    time.sleep(0.5)
                gone = time.monotonic()
            finally:
                # The chains ask until this is set, so the pool's shutdown would wait on them past a failure.
                removing.set()
            cut = upgrading.result()
            assert cut.returncode == 0, cut.stderr
            measured = f"the deployment deleted {gone - started:.0f} s into the upgrade"
            ended = 0.0
            for stream, futures in chains.items():
                answers = [a for future in futures for a in future.result()]
                # Each answer before the upgrade ends whole; one asked as it ran may find e3 going or gone, and is refused.
                assert all(ended_as_a_removal_allows(a, started) for a in answers), (
                    stream,
                    answers,
                    measured,
                )
                # A removal isn't a revocation: an answer open as e3 goes, streamed or not yet, finishes too.
                assert any(
                    a["whole"] and a["started"] <= present and a["ended"] >= gone
                    for a in answers
                ), (
                    f"no answer {'streamed' if stream else 'not streamed'} was open as e3 went: {measured}",
                    answers,
                )
                ended = max([ended, *(a["ended"] for a in answers)])
            deadline = ended + 10
            while loaded(removed):
                assert time.monotonic() < deadline, (
                    "Lemonade kept the removed engine loaded"
                )
                time.sleep(1)
            ended = time.monotonic()
        assert_whole(load.between(started, ended), model)
        assert lemonade_pod()["metadata"]["uid"] == before, "Lemonade restarted"
    finally:
        roll_back(revision)


@pytest.mark.download_change
def test_changing_an_engine_drops_no_request(tmp_path, gateway, finance_key, settled):
    installed = values()
    revision = json.loads(helm("status", "lemonade", "-o", "json").stdout)["version"]
    model = installed["models"][0]["name"]
    before = lemonade_pod()["metadata"]["uid"]
    changed = [
        {**e, "ctxSize": e["ctxSize"] // 2}
        if e["tags"] == ["finance"] and e["model"] == model
        else e
        for e in installed["engines"]
    ]
    assert changed != installed["engines"], installed["engines"]
    try:
        with (
            Load(
                gateway, finance_key, model, threads=3, name="change-streamed"
            ) as streamed,
            Load(
                gateway, finance_key, model, threads=2, name="change", stream=False
            ) as unstreamed,
        ):
            time.sleep(5)
            started = time.monotonic()
            upgraded = upgrade_models(tmp_path, installed["models"], changed)
            assert upgraded.returncode == 0, upgraded.stderr
            until_ready({e["name"]: ("True", "EngineReady") for e in changed})
            time.sleep(10)
            ended = time.monotonic()
        window = streamed.between(started, ended) + unstreamed.between(started, ended)
        assert_whole(window, model)
        held = max(a.first_event - a.started for a in window)
        print(f"the longest wait to a first event was {held:.1f} s")
        assert lemonade_pod()["metadata"]["uid"] == before, "Lemonade restarted"
    finally:
        roll_back(revision)


@pytest.mark.download_rollback
# Past the setup and the 600 s the changed engines get to unload, so a slow answer fails that assertion.
@pytest.mark.timeout(1200, method="thread")
def test_a_rollback_while_the_changed_engines_answer_loads_the_old_ones_only_once_those_unload(
    tmp_path, gateway, finance_key, settled
):
    installed = values()
    revision = release()["version"]
    model = installed["models"][0]["name"]
    before = lemonade_pod()["metadata"]["uid"]
    old = {
        item["metadata"]["name"]
        for item in json.loads(kubectl("get", "modeldeployments", "-o", "json"))[
            "items"
        ]
    }
    changed = [
        {**e, "ctxSize": e["ctxSize"] // 2} if e["model"] == model else e
        for e in installed["engines"]
    ]
    upgraded = upgrade_models(tmp_path, installed["models"], changed)
    assert upgraded.returncode == 0, upgraded.stderr
    until_ready({e["name"]: ("True", "EngineReady") for e in changed})
    now = {
        item["metadata"]["name"]
        for item in json.loads(kubectl("get", "modeldeployments", "-o", "json"))[
            "items"
        ]
    }
    new = now - old
    retired = old - now
    assert new and retired, (old, new)
    try:
        streams = 2
        rate, tokens = held_tokens(gateway, finance_key, model, streams)
        pool = concurrent.futures.ThreadPoolExecutor(streams)
        try:
            answers = [
                pool.submit(long_answer, gateway, finance_key, model, True, tokens)
                for _ in range(streams)
            ]
            deadline = time.monotonic() + 120
            while not any(loaded(name) for name in new):
                assert time.monotonic() < deadline, "no changed engine loaded"
                time.sleep(1)
            # Lemonade kept the old engines' registrations, so the rollback lists them again while the
            # changed ones still answer.
            started = time.monotonic()
            roll_back(revision)
            assert not any(answer.done() for answer in answers), (
                f"an answer ended before the rollback did: {rate:.1f} tokens/s on a short stream, {tokens} tokens "
                f"each, the rollback {time.monotonic() - started:.0f} s"
            )
            deadline = time.monotonic() + 600
            while any(loaded(name) for name in new):
                assert not any(loaded(name) for name in retired), (
                    "an old engine loaded beside a changed one still answering"
                )
                assert time.monotonic() < deadline, (
                    f"a changed engine never unloaded: {rate:.1f} tokens/s on a short stream, {tokens} tokens each"
                )
                time.sleep(1)
            for answer in answers:
                streamed = answer.result()
                assert streamed["status"] == 200 and streamed["whole"], streamed
        finally:
            # Not waiting for the streams, which no timeout bounds while tokens come, so a failure reports at once.
            pool.shutdown(wait=False)
        until_ready({e["name"]: ("True", "EngineReady") for e in installed["engines"]})
        asked(gateway, finance_key, model)
        assert lemonade_pod()["metadata"]["uid"] == before, "Lemonade restarted"
    finally:
        if release()["version"] == revision + 1:
            roll_back(revision)


@pytest.mark.download_change
def test_a_settings_change_drains_and_drops_no_request(tmp_path, gateway, finance_key):
    installed = values()
    revision = json.loads(helm("status", "lemonade", "-o", "json").stdout)["version"]
    model = installed["models"][0]["name"]
    before = lemonade_pod()["metadata"]["uid"]
    settings = installed.get("settings", {})
    try:
        with Load(gateway, finance_key, model, threads=4, name="settings") as load:
            time.sleep(5)
            started = time.monotonic()
            changed = tmp_path / "settings.json"
            changed.write_text(
                json.dumps(
                    {
                        "settings": {
                            **settings,
                            "ctx_size": settings.get("ctx_size", 4096) // 2,
                        }
                    }
                )
            )
            upgraded = helm(
                "upgrade",
                "lemonade",
                str(CHART),
                "--reset-then-reuse-values",
                "--timeout=10m",
                "-f",
                str(changed),
            )
            assert upgraded.returncode == 0, upgraded.stderr
            after = lemonade_pod()["metadata"]["uid"]
            until_ready(
                {e["name"]: ("True", "EngineReady") for e in installed["engines"]}
            )
            time.sleep(10)
            ended = time.monotonic()
        window = load.between(started, ended)
        assert_whole(window, model)
        gap = max(a.first_event - a.started for a in window)
        print(f"the restart's longest wait to a first event was {gap:.1f} s")
        assert after != before, "a settings change didn't restart Lemonade"
    finally:
        roll_back(revision)


@pytest.mark.download_change
def test_a_build_change_restarts_lemonade_once_onto_its_new_builds_with_no_stop(
    tmp_path, gateway, finance_key, settled
):
    installed = values()
    if installed.get("backend") not in ("cpu", "vulkan"):
        raise pytest.UsageError(
            "run on an install with backend cpu or vulkan, whose builds install without its devices"
        )
    revision = json.loads(helm("status", "lemonade", "-o", "json").stdout)["version"]
    model = installed["models"][0]["name"]
    before = lemonade_pod()
    since = datetime.datetime.now(datetime.UTC)
    settings = installed.get("settings", {})
    # The llama.cpp release before the image's own, which publishes the same builds.
    llamacpp = {**settings.get("llamacpp", {}), f"{installed['backend']}_bin": "b12972"}
    try:
        with Load(gateway, finance_key, model, threads=4, name="builds") as load:
            time.sleep(5)
            started = time.monotonic()
            upgraded = helm(
                "upgrade",
                "lemonade",
                str(CHART),
                "--reset-then-reuse-values",
                "--timeout=10m",
                "--set-json",
                f"settings.llamacpp={json.dumps(llamacpp)}",
            )
            assert upgraded.returncode == 0, upgraded.stderr
            until_ready(
                {e["name"]: ("True", "EngineReady") for e in installed["engines"]}
            )
            time.sleep(10)
            ended = time.monotonic()
        assert_whole(load.between(started, ended), model)
        after = lemonade_pod()
        assert after["metadata"]["uid"] != before["metadata"]["uid"], (
            "new builds didn't restart Lemonade"
        )
        assert not stopped_since(since), "a stop Job ran"
        key = after["metadata"]["annotations"]["checksum/builds"]
        assert key != before["metadata"]["annotations"]["checksum/builds"]
        version = kubectl(
            "exec",
            "deploy/lemonade",
            "-c",
            "lemonade",
            "--",
            "cat",
            f"/var/lib/lemonade/builds/{key}/bin/llamacpp/{installed['backend']}/version.txt",
        )
        assert version.strip() == "b12972", version
    finally:
        roll_back(revision)


@pytest.mark.download_change
@pytest.mark.parametrize("through", ["gateway", "loopback"])
def test_a_stopping_lemonade_waits_for_an_answer_whose_engine_is_still_loading(
    through, gateway, finance_key
):
    installed = values()
    model = installed["models"][0]["name"]
    pod = lemonade_pod()
    name = pod["metadata"]["name"]
    (container,) = [c for c in pod["spec"]["containers"] if c["name"] == "lemonade"]
    engines = [
        item["metadata"]["name"]
        for item in json.loads(kubectl("get", "modeldeployments", "-o", "json"))[
            "items"
        ]
        if "finance" in item["spec"]["trustedFor"]
    ]
    # A Lemonade the test before restarted takes work once the gateway reads its registrations; until
    # then an answer waits in the gateway, not on a load.
    until_ready({e["name"]: ("True", "EngineReady") for e in installed["engines"]})
    # The gateway then loads each engine ahead, once per Lemonade, and logs how each load went; Lemonade runs the
    # loads one at a time, seconds each on a slow runner. Once all have ended, an engine unloaded stays unloaded.
    deadline = time.monotonic() + 300
    while True:
        logged = kubectl(
            "logs",
            "deploy/lemonade-gateway",
            f"--since-time={pod['status']['startTime']}",
        ).splitlines()
        waiting = [
            engine
            for engine in engines
            if not any(
                f'"deployment":"{engine}"' in line and "first request" in line
                for line in logged
            )
        ]
        if not waiting:
            break
        assert time.monotonic() < deadline, (
            f"the gateway logged no load ahead of a first request for {waiting} in 300 s; if its preload's log "
            'lines no longer carry "first request" and "deployment", this test must read their new form'
        )
        time.sleep(2)
    for engine in engines:
        kubectl(
            "exec",
            name,
            "-c",
            "lemonade",
            "--",
            "sh",
            "-c",
            'curl -s -o /dev/null -H "Authorization: Bearer $LEMONADE_API_KEY" -H "Content-Type: application/json" '
            f'-d \'{{"model_name": "user.{engine}"}}\' http://127.0.0.1:13305/api/v1/unload',
        )
    assert not any(loaded(engine) for engine in engines), engines
    shell, flag, script = container["lifecycle"]["preStop"]["exec"]["command"]
    assert script.startswith("sleep 2\n"), script
    # Through the gateway, or to Lemonade's port from inside its pod, as through a port-forward.
    (engine, *_) = kubectl(
        "exec",
        name,
        "-c",
        "lemonade",
        "--",
        "sh",
        "-c",
        f"awk '$3 == \"user.{model}\" {{ print $1 }}' /etc/lemonade/engines.txt",
    ).split()
    body = json.dumps(
        {
            "model": engine,
            "messages": [{"role": "user", "content": "Say yes."}],
            "max_tokens": 8,
        }
    )
    since = kubectl(
        "exec", name, "-c", "lemonade", "--", "date", "-u", "+%Y-%m-%dT%H:%M:%S.%NZ"
    ).strip()
    ended = []
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        if through == "gateway":
            answer = pool.submit(asked, gateway, finance_key, model)
        else:
            answer = pool.submit(
                kubectl,
                "exec",
                name,
                "-c",
                "lemonade",
                "--",
                "sh",
                "-c",
                'curl -sf -H "Authorization: Bearer $LEMONADE_API_KEY" -H "Content-Type: application/json" '
                f"-d '{body}' http://127.0.0.1:13305/api/v1/chat/completions",
            )
        answer.add_done_callback(ended.append)
        # On its way through the gateway, the answer can take seconds to reach Lemonade, as on Windows; the drain
        # can only see it once Lemonade has it.
        deadline = time.monotonic() + 60
        while not any(
            f"Auto-loading model: user.{engine}" in line
            for line in kubectl(
                "logs", name, "-c", "lemonade", f"--since-time={since}"
            ).splitlines()
            for engine in engines
        ):
            assert not answer.done() and time.monotonic() < deadline, (
                "the answer didn't start its engine's load"
            )
            time.sleep(0.2)
        health = kubectl(
            "exec",
            name,
            "-c",
            "lemonade",
            "--",
            "sh",
            "-c",
            'curl -sf -H "Authorization: Bearer $LEMONADE_API_KEY" http://127.0.0.1:13305/api/v1/health',
        )
        held = {
            m["model_name"].removeprefix("user.")
            for m in json.loads(health)["all_models_loaded"]
        }
        assert not answer.done() and not held & set(engines), (
            "the answer didn't wait for its engine's load"
        )
        # Lemonade's own pre-stop drain, run without stopping it, and without its first pause, so it
        # first looks while the answer still waits for the load.
        drain = pool.submit(
            kubectl,
            "exec",
            name,
            "-c",
            "lemonade",
            "--",
            shell,
            flag,
            script.removeprefix("sleep 2\n"),
        )
        drain.add_done_callback(ended.append)
        answered = answer.result()
        drain.result()
    assert ended == [answer, drain], "the drain ended while an answer waited for a load"
    if through == "loopback":
        assert json.loads(answered)["choices"], answered
