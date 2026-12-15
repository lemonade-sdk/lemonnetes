"""The download Job: Lemonade takes turns with it, reaches nothing itself, can't change its engine builds or models, stays offline whatever its saved settings say, stays stopped when the Job fails, and doesn't start on a file changed since."""

import concurrent.futures
import copy
import datetime
import json
import pathlib
import re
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
# Saves offline as true or false in Lemonade's config.json, as a setting changed through Lemonade is.
SAVE_OFFLINE = (
    'my $p = "$ENV{HOME}/.config/lemonade/config.json"; my $c = {};'
    ' if (open my $f, "<", $p) { local $/; $c = decode_json(<$f>) }'
    ' $c->{offline} = $ARGV[0] eq "true" ? JSON::PP::true : JSON::PP::false;'
    ' open my $f, ">", $p or die $!; print $f encode_json($c)'
)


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
    """Checks that Lemonade's pod came after the latest download, and waited for it."""
    job = json.loads(kubectl("get", "job", "lemonade-download", "-o", "json"))
    assert job["status"].get("succeeded") == 1, job["status"]
    (pod,) = json.loads(kubectl("get", "pods", "-l", LEMONADE, "-o", "json"))["items"]
    created = datetime.datetime.fromisoformat(pod["metadata"]["creationTimestamp"])
    done = datetime.datetime.fromisoformat(job["status"]["completionTime"])
    assert created >= done, (created, done)
    waited = kubectl("logs", pod["metadata"]["name"], "-c", "download")
    assert "l8s: waiting for revision" in waited, waited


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


def test_a_wrong_pin_fails_the_upgrade_and_lemonade_stays_stopped_until_an_upgrade_without_it(
    tmp_path, declared
):
    revision = json.loads(helm("status", "lemonade", "-o", "json").stdout)["version"]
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
        replicas = kubectl("get", "deploy/lemonade", "-o", "jsonpath={.spec.replicas}")
        assert replicas == "0", replicas
        assert kubectl("get", "pods", "-l", LEMONADE, "-o", "name") == ""
        # With no models, no hook runs, so the upgrade itself starts Lemonade again.
        emptied = upgrade_models(tmp_path, [], engines=[])
        assert emptied.returncode == 0, emptied.stderr
        kubectl("rollout", "status", "deploy/lemonade", "--timeout=5m")
        ready = kubectl(
            "get", "deploy/lemonade", "-o", "jsonpath={.status.readyReplicas}"
        )
        assert ready == "1", ready
    finally:
        roll_back(revision)
    started_after_download()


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
    started_after_download()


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
    started_after_download()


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


def test_l8s_models_add_rolls_nothing_back_while_another_upgrade_holds_the_release():
    # A download Job no node can schedule holds the other upgrade in its pre-upgrade hooks, with
    # its revision pending, until its timeout.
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
            ["l8s", "models", "add", "--chart", str(CHART), "Qwen3-1.7B-GGUF"],
            check=False,
            capture_output=True,
            text=True,
        )
        assert added.returncode != 0, added.stderr
        assert "another operation" in added.stderr, added.stderr
        assert "Helm made no new revision" in added.stderr, added.stderr
        assert "rolling lemonade back" not in added.stderr, added.stderr
        held = release()
        assert held["version"] == revision + 1, (revision, held["version"])
        assert held["info"]["status"] == "pending-upgrade", held["info"]
    finally:
        holder.wait(timeout=300)
    roll_back(revision)
    serving()


def test_on_helm_4_2_or_later_a_plain_rollback_right_after_a_wrong_pin_starts_lemonade(
    tmp_path, declared
):
    # The wrong pin renames the model's Model object, which the failed revision never made; Helm 3
    # and Helm 4 before 4.2.0 then fail a rollback with no revision named, as troubleshooting says.
    version = helm("version", "--template", "{{.Version}}").stdout.strip()
    numbers = tuple(
        int(part) for part in version.lstrip("v").split("+")[0].split("-")[0].split(".")
    )
    if numbers < (4, 2, 0):
        pytest.skip(f"Helm {version} fails a plain rollback after a failed upgrade")
    revision = json.loads(helm("status", "lemonade", "-o", "json").stdout)["version"]
    wrong = copy.deepcopy(declared)
    wrong[0]["checkpoints"]["main"]["files"] = {
        path: "0" * 64 for path in wrong[0]["checkpoints"]["main"]["files"]
    }
    upgraded = upgrade_models(tmp_path, wrong)
    assert upgraded.returncode != 0, upgraded.stdout
    try:
        # As the troubleshooting playbook's first rollback, with no revision named.
        roll_back()
        status = json.loads(helm("status", "lemonade", "-o", "json").stdout)
        assert status["info"]["status"] == "deployed", status["info"]
        previous = helm(
            "get", "values", "lemonade", "--revision", str(revision), "-o", "json"
        )
        assert helm("get", "values", "lemonade", "-o", "json").stdout == previous.stdout
        started_after_download()
        assert downloaded(declared[0]["name"])
    finally:
        replicas = kubectl("get", "deploy/lemonade", "-o", "jsonpath={.spec.replicas}")
        if replicas == "0":
            roll_back(revision)


def test_lemonade_can_change_nothing_on_its_volume_but_its_settings():
    # The pod after the latest download, alone, so the files below are the ones it runs.
    started_after_download()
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
        ' echo probe >"$HOME/.config/probe" && rm "$HOME/.config/probe" && echo "wrote .config"'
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
    assert tried.stdout.splitlines() == ["wrote .config"], evidence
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


def test_a_file_changed_after_the_download_keeps_lemonade_from_starting_until_an_upgrade(
    tmp_path, declared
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
    # Lemonade's pod can't write the file, so it changes as damaged storage could change it.
    flip_on_the_volume(path)
    try:
        kubectl("delete", "pods", "-l", LEMONADE)
        kubectl(
            "wait",
            "pods",
            "-l",
            LEMONADE,
            "--for=jsonpath={.status.initContainerStatuses[0].lastState.terminated.exitCode}=2",
            "--timeout=3m",
        )
        (pod,) = json.loads(kubectl("get", "pods", "-l", LEMONADE, "-o", "json"))[
            "items"
        ]
        assert "running" not in pod["status"]["containerStatuses"][0]["state"], pod
        # The init container keeps retrying, and its log is the latest run's, so read one that has ended.
        differs = f"l8s: user.{name} differs from its pins"
        deadline = time.monotonic() + 120
        while True:
            log = subprocess.run(
                ["kubectl", "-n", "lemonade", "logs", pod["metadata"]["name"]]
                + ["-c", "download"],
                check=False,
                capture_output=True,
                text=True,
            ).stdout
            if differs in log or time.monotonic() > deadline:
                break
            time.sleep(1)
        assert f"{pinned}: FAILED" in log, log
        assert differs in log, log
    finally:
        # The download Job deletes the file that differs, and downloads it again.
        upgraded = upgrade_models(tmp_path, declared)
        assert upgraded.returncode == 0, upgraded.stderr
        kubectl("rollout", "status", "deploy/lemonade", "--timeout=15m")
    started_after_download()
    checked = kubectl(
        "exec", "deploy/lemonade", "-c", "lemonade", "--", "sha256sum", path
    )
    assert checked.split()[0] == declared[0]["checkpoints"]["main"]["files"][pinned], (
        checked
    )


def test_adding_a_model_downloads_it_before_lemonade_serves_it_and_removing_it_deletes_it(
    tmp_path, declared
):
    again = {**declared[0], "name": f"{declared[0]['name']}-Again"}
    upgraded = upgrade_models(tmp_path, [*declared, again])
    try:
        assert upgraded.returncode == 0, upgraded.stderr
        kubectl("rollout", "status", "deploy/lemonade", "--timeout=15m")
        started_after_download()
        assert downloaded(again["name"])
    finally:
        roll_back()
    asked = kubectl(
        "exec",
        "deploy/lemonade",
        "-c",
        "lemonade",
        "--",
        "sh",
        "-c",
        'curl -s -o /dev/null -w "%{http_code}" -H "Authorization: Bearer $LEMONADE_API_KEY" '
        f'"http://127.0.0.1:13305/v1/models/user.{again["name"]}"',
    )
    assert asked == "404", asked
    # The two names shared their files, so the declared one's came back with the rollback's download.
    assert downloaded(declared[0]["name"])


def test_a_changed_checkpoint_under_a_declared_name_registers_again_and_back_at_the_rollback(
    tmp_path, declared
):
    # The same file, named in full, as a catalog entry's checkpoint may change between Lemonade releases.
    repo, variant = declared[0]["checkpoints"]["main"]["checkpoint"].split(":")
    (path,) = declared[0]["checkpoints"]["main"]["files"]
    assert path != variant, path
    changed = copy.deepcopy(declared)
    changed[0]["checkpoints"]["main"]["checkpoint"] = f"{repo}:{path}"
    upgraded = upgrade_models(tmp_path, changed)
    try:
        assert upgraded.returncode == 0, upgraded.stderr
        kubectl("rollout", "status", "deploy/lemonade", "--timeout=15m")
        started_after_download()
        assert downloaded(declared[0]["name"])
        log = kubectl("logs", "job/lemonade-download")
        assert f"Deleting model: user.{declared[0]['name']}" in log, log
    finally:
        roll_back()
    started_after_download()
    assert downloaded(declared[0]["name"])


def test_an_offline_saved_in_lemonades_settings_changes_neither_lemonade_nor_the_download(
    tmp_path, declared
):
    name = declared[0]["name"]
    save = ["exec", "deploy/lemonade", "-c", "lemonade", "--", "perl", "-MJSON::PP"]
    kubectl(*save, "-e", SAVE_OFFLINE, "false")
    kubectl("delete", "pods", "-l", LEMONADE)
    kubectl("rollout", "status", "deploy/lemonade", "--timeout=5m")
    pulled = subprocess.run(
        ["kubectl", "-n", "lemonade", "exec", "deploy/lemonade", "-c", "lemonade"]
        + ["--", "lemonade", "pull", f"user.{name}"],
        check=False,
        capture_output=True,
        text=True,
    )
    assert pulled.returncode != 0, pulled
    assert "Lemond is in offline mode" in pulled.stdout + pulled.stderr, pulled
    kubectl(*save, "-e", SAVE_OFFLINE, "true")
    saved = {**declared[0], "name": f"{name}-Saved"}
    upgraded = upgrade_models(tmp_path, [*declared, saved])
    try:
        assert upgraded.returncode == 0, upgraded.stderr
        kubectl("rollout", "status", "deploy/lemonade", "--timeout=15m")
        assert downloaded(saved["name"])
    finally:
        roll_back()
