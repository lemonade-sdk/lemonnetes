"""The check that stops a host's Lemonade when its ROCm engines serve more than one label and amdgpu
doesn't isolate GPU processes, run as Lemonade's container runs it, on a sysfs tree made here."""

import os
import pathlib
import re
import subprocess
import sys

import pytest

TEMPLATE = (
    pathlib.Path(__file__).parent.parent
    / "deploy"
    / "chart"
    / "lemonnetes"
    / "templates"
    / "deployment.yaml"
)
# Lemonade's container runs the check with sh on Linux, against a sysfs of symlinks.
pytestmark = pytest.mark.skipif(
    sys.platform == "win32", reason="the check runs in Lemonade's Linux container"
)
NOT_SET = "l8s: amdgpu's enforce_isolation isn't 1 on every partition"
UNABLE = "'s amdgpu offers no enforce_isolation, or no cleaner shader"


def check(drm: pathlib.Path) -> subprocess.CompletedProcess:
    found = re.search(
        r"^( *)drm=/sys/class/drm\n(.*?\n)\1done\n",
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


def card(
    drm: pathlib.Path,
    name: str,
    value: str | None,
    cleaner: bool = True,
    driver: str = "amdgpu",
) -> pathlib.Path:
    device = drm / name / "device"
    device.mkdir(parents=True)
    bound = drm.parent / "drivers" / driver
    bound.mkdir(parents=True, exist_ok=True)
    (device / "driver").symlink_to(bound)
    if cleaner:
        (device / "run_cleaner_shader").write_text("")
    if value is not None:
        (device / "enforce_isolation").write_text(value)
    return device / "enforce_isolation"


@pytest.mark.parametrize(
    ("cards", "refused"),
    [
        ({"card1": "0\n"}, NOT_SET),
        ({"card1": "1\n"}, None),
        ({"card0": "1\n", "card1": "0\n"}, NOT_SET),
        ({"card0": "1\n", "card1": "1\n"}, None),
        ({"card1": "1 1\n"}, None),
        ({"card1": "1 0\n"}, NOT_SET),
        ({"card1": "2\n"}, NOT_SET),
        ({"card1": ""}, NOT_SET),
        ({"card1": None}, UNABLE),
        ({}, None),
    ],
)
def test_lemonade_starts_only_where_every_partition_of_every_amdgpu_gpu_isolates(
    tmp_path, cards, refused
):
    drm = tmp_path / "drm"
    for name, value in cards.items():
        card(drm, name, value)
    ran = check(drm)
    assert ran.returncode == (1 if refused else 0), ran
    if refused:
        assert refused in ran.stdout, ran


def test_a_gpu_without_the_cleaner_shader_refuses_though_it_reads_1(tmp_path):
    drm = tmp_path / "drm"
    card(drm, "card0", "1\n")
    card(drm, "card1", "1\n", cleaner=False)
    ran = check(drm)
    assert ran.returncode == 1, ran
    assert f"{drm}/card1{UNABLE}" in ran.stdout, ran


def test_an_amdgpu_gpu_without_the_setting_refuses_beside_one_that_reads_1(tmp_path):
    drm = tmp_path / "drm"
    card(drm, "card0", "1\n")
    card(drm, "card1", None)
    ran = check(drm)
    assert ran.returncode == 1, ran
    assert f"{drm}/card1{UNABLE}" in ran.stdout, ran


def test_other_drivers_cards_connectors_and_a_host_with_no_amdgpu_gpu_pass(tmp_path):
    drm = tmp_path / "drm"
    card(drm, "card1", "1\n")
    card(drm, "card2", None, cleaner=False, driver="i915")
    (drm / "card1-DP-1").mkdir()
    assert check(drm).returncode == 0
    no_amdgpu = tmp_path / "other" / "drm"
    card(no_amdgpu, "card0", None, cleaner=False, driver="i915")
    assert check(no_amdgpu).returncode == 0


def test_a_gpu_whose_value_can_t_be_read_refuses_beside_one_that_reads_1(tmp_path):
    if os.geteuid() == 0:
        pytest.skip("root reads a file whatever its mode")
    drm = tmp_path / "drm"
    card(drm, "card0", "1\n")
    card(drm, "card1", "1\n").chmod(0)
    ran = check(drm)
    assert (ran.returncode, NOT_SET in ran.stdout) == (1, True), ran


def test_the_refusal_s_commands_set_every_partition_of_every_gpu(tmp_path):
    drm = tmp_path / "sys" / "class" / "drm"
    files = [card(drm, "card0", "0 0 0\n"), card(drm, "card1", "0\n")]
    ran = check(drm)
    now = ran.stdout.splitlines()[1].strip()
    assert now.startswith("for d in /sys/class/drm/card*/"), ran
    command = now.replace("/sys/class/drm", str(drm)).replace("sudo ", "")
    unable = card(drm, "card2", "0\n", cleaner=False)
    subprocess.run(["sh", "-c", command], check=True, capture_output=True)
    # A GPU without the cleaner shader isn't set: 1 there would serialize it, and clear nothing.
    assert [file.read_text() for file in [*files, unable]] == ["1 1 1\n", "1\n", "0\n"]
