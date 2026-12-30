"""Options, markers' effects, failure annotations, and fixtures for the tests: tests/unit needs no cluster, and
tests/e2e runs against a live Lemonnetes install."""

import json
import os
import pathlib
import re
import shutil
import subprocess
import threading
import urllib.parse

import pytest
import pytest_timeout
from cluster import CHART, ROOT, Keys, Lemonade, LoadedModel, helm

# Git's bash, as CI's steps run scripts: on Windows, the bash.exe in System32 and WindowsApps is WSL's.
BASH = shutil.which(
    "bash",
    path=os.pathsep.join(
        entry
        for entry in os.environ.get("PATH", "").split(os.pathsep)
        if pathlib.PureWindowsPath(entry).name.lower()
        not in {"system32", "windowsapps"}
    ),
)
NEEDS_BASH = pytest.mark.skipif(
    BASH is None,
    reason="no bash but WSL's on PATH; CI's steps run the script with Git's",
)


def rendered(template: str) -> str:
    """One of the chart's templates, as it renders on the CPU with the e2e models and their finance engine."""
    engines = json.loads((ROOT / "tests/e2e/engines.json").read_text())["engines"]
    finance = [e for e in engines if e["name"] == "finance"]
    sets = [
        "node=node-a",
        "devices=null",
        "backend=cpu",
        "tools.enabled=false",
        "gateway.image=example.com/l8s-gateway:test",
        "slimImage=example.com/l8s-lemonade:test",
        "clusterDNS.serviceIP=10.96.0.10",
        "gateway.apiServer.cidrs={192.0.2.1/32}",
        "gateway.apiServer.ports={6443}",
    ]
    return subprocess.run(
        ["helm", "template", "lemonade", str(CHART)]
        + ["-f", str(ROOT / "tests/e2e/models.yaml")]
        + ["--set-json", f"engines={json.dumps(finance)}"]
        + [arg for value in sets for arg in ("--set", value)]
        + ["--show-only", f"templates/{template}"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout


def pytest_addoption(parser: pytest.Parser) -> None:
    parser.addoption(
        "--backend", help="the llama.cpp backend the install runs, such as vulkan"
    )
    parser.addoption(
        "--model", default="Qwen3-0.6B", help="a model the install declares"
    )
    parser.addoption(
        "--gateway",
        help="the gateway's URL, such as https://localhost:13308, to test it too",
    )
    parser.addoption(
        "--hosts",
        action="store_true",
        help="test several hosts, against the k3d install of tests/e2e/hosts.yaml",
    )
    parser.addoption(
        "--npu-model",
        help="an flm model the install declares, to test the NPU where a Node offers it",
    )
    parser.addoption(
        "--upgrades",
        action="store_true",
        help="upgrade the install and roll it back, to test what an upgrade changes",
    )


def declared_engines() -> set[str] | None:
    """The names of the engines the install declares, or `None` without Helm, or if it can't read the install."""
    try:
        read = helm("get", "values", "lemonade", "-o", "json")
    except FileNotFoundError:
        return None
    if read.returncode != 0:
        return None
    return {engine["name"] for engine in json.loads(read.stdout).get("engines") or []}


def pytest_collection_modifyitems(
    config: pytest.Config, items: list[pytest.Item]
) -> None:
    # A thread, unlike a signal, also ends a hung test on Windows.
    for item in items:
        if item.get_closest_marker("timeout") is None:
            item.add_marker(pytest.mark.timeout(600, method="thread"))
        if item.get_closest_marker("upgrades") and not config.getoption("--upgrades"):
            item.add_marker(
                pytest.mark.skip(
                    reason="run with --upgrades, which upgrades the install and rolls it back"
                )
            )
        if item.get_closest_marker("hosts") and not config.getoption("--hosts"):
            item.add_marker(
                pytest.mark.skip(
                    reason="run with --hosts against the k3d install of tests/e2e/hosts.yaml"
                )
            )
    gateway = config.getoption("--gateway")
    if gateway and urllib.parse.urlsplit(gateway).hostname in (
        "localhost",
        "127.0.0.1",
    ):
        forwarded = [i for i in items if i.get_closest_marker("load_balancer")]
        config.hook.pytest_deselected(items=forwarded)
        items[:] = [item for item in items if item not in forwarded]
    needing = [item for item in items if item.get_closest_marker("engines")]
    declared = declared_engines() if needing else None
    if declared is None:
        return
    missing = [
        item
        for item in needing
        if not {name for m in item.iter_markers("engines") for name in m.args}
        <= declared
    ]
    if missing:
        config.hook.pytest_deselected(items=missing)
        items[:] = [item for item in items if item not in missing]


ANNOTATIONS = {"left": 10}
# The arguments pytest prints for a failing frame, one name = value per line, such as the keys.
ARGUMENT = re.compile(r"^[A-Za-z_]\w* = .*$\n?", re.MULTILINE)


def annotate(title: str, text: str) -> None:
    """Shows `text`, a failure without its frames' arguments and with the tests' keys by name, on the GitHub Actions
    run's page as an error, which anyone can read signed out, through .github/scripts/annotate.sh, which masks the
    rest as it masks CI's other annotations."""
    if (
        os.environ.get("GITHUB_ACTIONS") != "true"
        or ANNOTATIONS["left"] == 0
        or BASH is None
    ):
        return
    ANNOTATIONS["left"] -= 1
    for name, value in os.environ.items():
        if name.startswith("KEY") or name == "OPENAI_API_KEY":
            for secret in value.split():
                text = text.replace(secret, f"<{name}>")
    shown = subprocess.run(
        [BASH, str(ROOT / ".github/scripts/annotate.sh"), "error", title],
        input=ARGUMENT.sub("", text),
        capture_output=True,
        text=True,
        check=False,
    )
    print(shown.stdout or shown.stderr, end="", flush=True)


def pytest_runtest_logreport(report: pytest.TestReport) -> None:
    # A timeout ends the run before pytest's summary, so each failure also prints when it happens.
    if report.failed:
        print(f"\n{report.nodeid}\n{report.longreprtext}", flush=True)
        annotate(report.nodeid, report.longreprtext)


def pytest_timeout_set_timer(
    item: pytest.Item, settings: pytest_timeout.Settings
) -> bool | None:
    # pytest-timeout's own thread timer, with an annotation first, since its os._exit skips every report.
    if settings.method != "thread":
        return None

    def expire() -> None:
        annotate(
            f"Timeout: {item.nodeid}",
            f"{item.nodeid} ran past its {settings.timeout:g} s limit",
        )
        pytest_timeout.timeout_timer(item, settings)

    timer = threading.Timer(settings.timeout, expire)
    timer.name = f"pytest_timeout {item.nodeid}"

    def cancel() -> None:
        timer.cancel()
        timer.join()

    item.cancel_timeout = cancel
    timer.start()
    return True


@pytest.fixture(scope="session")
def backend(pytestconfig: pytest.Config) -> str:
    chosen = pytestconfig.getoption("--backend")
    if chosen is None:
        raise pytest.UsageError("--backend is required: the backend the install runs")
    return chosen


@pytest.fixture(scope="session")
def model(pytestconfig: pytest.Config) -> str:
    return pytestconfig.getoption("--model")


@pytest.fixture(scope="session")
def lemonade() -> Lemonade:
    base_url = os.environ.get("OPENAI_BASE_URL")
    key = os.environ.get("OPENAI_API_KEY")
    if not base_url or not key:
        raise pytest.UsageError(
            "set OPENAI_BASE_URL and OPENAI_API_KEY as the README does"
        )
    return Lemonade(base_url, key)


@pytest.fixture(scope="session")
def loaded_model(model: str, lemonade: Lemonade) -> LoadedModel:
    status, body, _ = lemonade.call("unload", {})
    assert status == 200, body
    before = lemonade.gpu_gb_used()
    status, body, _ = lemonade.call("load", {"model_name": model}, timeout=1800)
    assert status == 200, body
    after = lemonade.gpu_gb_used()
    status, health, _ = lemonade.call("health")
    assert status == 200, health
    entries = [m for m in health["all_models_loaded"] if m["model_name"] == model]
    assert entries, f"health doesn't list {model} as loaded: {health}"
    return LoadedModel(
        entry=entries[0],
        gpu_gb_gained=None if before is None else after - before,
    )


@pytest.fixture(scope="session")
def gateway(pytestconfig: pytest.Config) -> Lemonade:
    url = pytestconfig.getoption("--gateway")
    if not url:
        pytest.skip("run with --gateway URL against an install with the gateway")
    ca = os.environ.get("GATEWAY_CA")
    if not ca:
        raise pytest.UsageError("set GATEWAY_CA to the gateway's CA certificate")
    return Lemonade(url, "", ca)


@pytest.fixture(scope="session")
def keys() -> "Keys":
    return Keys(
        {
            name.removeprefix("KEY_").lower(): value
            for name, value in os.environ.items()
            if name.startswith("KEY_")
        }
    )
