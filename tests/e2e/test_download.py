"""The download Job and updates: Lemonade takes turns with the Job only to change builds, reaches nothing itself, can't change its engine builds or models, keeps serving when the Job fails, and registers, drains, and replaces engines without a restart, dropping no request."""

import concurrent.futures
import copy
import datetime
import json
import os
import pathlib
import socket
import subprocess
import time
import urllib.request

import pytest
from conftest import Lemonade, Load, endings, kubectl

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


@pytest.fixture(scope="module")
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


def test_a_wrong_pin_fails_the_upgrade_and_lemonade_keeps_serving(
    tmp_path, declared, gateway, finance_key, settled
):
    revision = json.loads(helm("status", "lemonade", "-o", "json").stdout)["version"]
    before = lemonade_pod()["metadata"]["uid"]
    pinned = declared[0]["checkpoints"]["main"]["files"]
    wrong = copy.deepcopy(declared)
    wrong[0]["checkpoints"]["main"]["files"] = {path: "0" * 64 for path in pinned}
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
        assert_whole(load.between(started, ended), declared[0]["name"])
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


def lemonade_ready() -> bool:
    """Whether Lemonade's pod is ready, as its Service's endpoints follow it."""
    (pod,) = json.loads(kubectl("get", "pods", "-l", LEMONADE, "-o", "json"))["items"]
    return any(
        c["type"] == "Ready" and c["status"] == "True"
        for c in pod["status"].get("conditions", [])
    )


def test_a_file_changed_while_lemonade_serves_takes_it_out_of_rotation_until_it_matches_again(
    declared,
):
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
    before = lemonade_pod()["metadata"]["uid"]
    # Checked once already: Lemonade serves the model's engines.
    assert lemonade_ready()
    flip_on_the_volume(path)
    try:
        deadline = time.monotonic() + 120
        while lemonade_ready():
            assert time.monotonic() < deadline, (
                "Lemonade stayed in rotation with a file that differs from its pin"
            )
            time.sleep(1)
        log = kubectl("logs", "deploy/lemonade", "-c", "register")
        assert f"l8s: user.{name}'s files changed since their check" in log, log
    finally:
        # A second flip restores the file, and its check passes again.
        flip_on_the_volume(path)
    deadline = time.monotonic() + 120
    while not lemonade_ready():
        assert time.monotonic() < deadline, "Lemonade never came back into rotation"
        time.sleep(1)
    pod = json.loads(kubectl("get", "pods", "-l", LEMONADE, "-o", "json"))["items"][0]
    assert pod["metadata"]["uid"] == before, "Lemonade restarted"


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
        assert downloaded(declared[0]["name"])
        log = kubectl("logs", "job/lemonade-download")
        assert f"Deleting model: user.{declared[0]['name']}" in log, log
        assert lemonade_pod()["metadata"]["uid"] == before, "Lemonade restarted"
    finally:
        roll_back()
    until_ready(ready)
    assert downloaded(declared[0]["name"])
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


def long_answer(gateway: Lemonade, key: str, model: str, stream: bool) -> dict:
    """Asks for an answer of 3,000 tokens, as an open answer during an upgrade.

    Args:
        gateway: The gateway.
        key: The key to ask with.
        model: The model to ask.
        stream: Whether to stream it.

    Returns:
        The status, the error code if any, and for a stream, whether it ended whole and when.
    """
    body = {
        "model": model,
        "messages": [{"role": "user", "content": "Write a long story."}],
        "max_tokens": 3000,
        "ignore_eos": True,
        "enable_thinking": False,
        "stream": stream,
    }
    request = gateway.request("/v1/chat/completions", body, key=key)
    if not stream:
        status, _, answer = gateway.send(request, timeout=900)
        answered = json.loads(answer or b"{}")
        return {
            "status": status,
            "whole": status == 200
            and all(c.get("finish_reason") for c in answered.get("choices", [])),
            "answer": answered,
            "ended": time.monotonic(),
        }
    finished = done = False
    with urllib.request.urlopen(
        request, timeout=900, context=gateway.context
    ) as answer:
        for line in answer:
            event = line.removeprefix(b"data: ").strip()
            if not line.startswith(b"data: "):
                continue
            if event == b"[DONE]":
                done = True
                continue
            finished |= any(
                c.get("finish_reason") for c in json.loads(event).get("choices", [])
            )
        return {
            "status": answer.status,
            "whole": finished and done,
            "ended": time.monotonic(),
        }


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
        with (
            Load(gateway, finance_key, model, threads=4, name="remove") as load,
            concurrent.futures.ThreadPoolExecutor(3) as pool,
        ):
            streamed = pool.submit(long_answer, gateway, legal_key, model, True)
            unstreamed = pool.submit(long_answer, gateway, legal_key, model, False)
            time.sleep(5)
            started = time.monotonic()
            upgrading = pool.submit(
                upgrade_models, tmp_path, installed["models"], installed["engines"]
            )
            while kubectl(
                "get", "modeldeployments", "--ignore-not-found", "-o", "name", removed
            ):
                assert not upgrading.done(), upgrading.result().stderr
                time.sleep(0.5)
            assert not streamed.done() and not unstreamed.done(), (
                "an answer ended before the upgrade deleted its engine's deployment"
            )
            cut = upgrading.result()
            assert cut.returncode == 0, cut.stderr
            stream = streamed.result()
            assert stream["status"] == 200 and stream["whole"], stream
            # A removal isn't a revocation: an answer not yet streamed finishes too.
            whole = unstreamed.result()
            assert whole["whole"], whole
            deadline = max(stream["ended"], whole["ended"]) + 10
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
