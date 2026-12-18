"""The check that stops a host's Lemonade when its ROCm engines serve more than one label and amdgpu
doesn't isolate GPU processes, run as Lemonade's container runs it, on a sysfs tree made here."""

import pathlib
import re
import subprocess

import pytest

TEMPLATE = (
    pathlib.Path(__file__).parent.parent
    / "deploy"
    / "chart"
    / "lemonnetes"
    / "templates"
    / "deployment.yaml"
)
REFUSED = "l8s: set amdgpu's enforce_isolation to 1 on the host"


def check(drm: pathlib.Path) -> subprocess.CompletedProcess:
    found = re.search(
        r"^( *)drm=/sys/class/drm\n(.*?\n)\1fi\n",
        TEMPLATE.read_text(),
        re.MULTILINE | re.DOTALL,
    )
    assert found, "no isolation check in deployment.yaml"
    script = "set -eu\n" + found.group(0).replace("drm=/sys/class/drm", 'drm="$1"', 1)
    return subprocess.run(
        ["sh", "-c", script, "sh", str(drm)],
        capture_output=True,
        text=True,
        check=False,
    )


@pytest.mark.parametrize(
    ("cards", "refused"),
    [
        ({"card1": "0\n"}, True),
        ({"card1": "1\n"}, False),
        ({"card0": "1\n", "card1": "0\n"}, True),
        ({"card0": "1\n", "card1": "1\n"}, False),
        ({"card1": "1 1\n"}, False),
        ({"card1": "1 0\n"}, True),
        ({"card1": "2\n"}, True),
    ],
)
def test_lemonade_starts_only_where_every_amdgpu_device_isolates(
    tmp_path, cards, refused
):
    for card, value in cards.items():
        (tmp_path / card / "device").mkdir(parents=True)
        (tmp_path / card / "device" / "enforce_isolation").write_text(value)
    ran = check(tmp_path)
    assert (ran.returncode, REFUSED in ran.stdout) == (int(refused), refused), ran


def test_a_kernel_without_enforce_isolation_starts_lemonade_saying_so(tmp_path):
    (tmp_path / "card1" / "device").mkdir(parents=True)
    ran = check(tmp_path)
    assert ran.returncode == 0, ran
    assert "the host's amdgpu has no enforce_isolation" in ran.stdout, ran
