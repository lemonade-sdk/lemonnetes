"""The CPU Lemonade's split of its CPUs among its llama.cpp engines, run as its container runs it, on a
config directory and cgroup file made here."""

import os
import pathlib
import re
import subprocess
import sys

import pytest
from conftest import ROOT

TEMPLATE = ROOT / "deploy" / "chart" / "lemonnetes" / "templates" / "deployment.yaml"
pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="the split runs in Lemonade's Linux container")


def threads(config: pathlib.Path, cpu_max: pathlib.Path) -> subprocess.CompletedProcess:
    found = re.search(
        r'^( *)engines=0\n.*?\n\1if \[ "\$engines" -gt 0 \]; then\n.*?\n\1fi\n',
        TEMPLATE.read_text(),
        re.MULTILINE | re.DOTALL,
    )
    assert found, "no CPU split in deployment.yaml"
    split = found.group(0).replace("/etc/lemonade", '"$1"').replace("/sys/fs/cgroup/cpu.max", '"$2"')
    script = "set -eu\n" + split + 'echo "${LLAMA_ARG_THREADS:-unset}"\n'
    return subprocess.run(
        ["sh", "-c", script, "sh", str(config), str(cpu_max)],
        capture_output=True,
        text=True,
        check=False,
    )


def config(tmp_path: pathlib.Path, recipes: list[str]) -> pathlib.Path:
    directory = tmp_path / "lemonade"
    directory.mkdir()
    lines = []
    for index, recipe in enumerate(recipes):
        (directory / f"model-{index}.json").write_text(f'{{"recipe": "{recipe}"}}\n')
        lines.append(f"engine-{index} 13305 user.model-{index} model-{index}.json")
    (directory / "engines.txt").write_text("".join(f"{line}\n" for line in lines))
    return directory


@pytest.mark.parametrize(
    ("cpu_max", "recipes", "expected"),
    [
        ("800000 100000\n", ["llamacpp", "llamacpp"], "4"),
        ("800000 100000\n", ["llamacpp", "whispercpp"], "8"),
        ("50000 100000\n", ["llamacpp"], "1"),
        (None, ["llamacpp", "llamacpp"], str(max(1, os.cpu_count() // 2))),
        ("max 100000\n", ["llamacpp"], str(os.cpu_count())),
        ("800000 100000\n", ["whispercpp"], "unset"),
    ],
)
def test_each_llama_cpp_engine_takes_its_share_of_the_pod_s_cpus(tmp_path, cpu_max, recipes, expected):
    cgroup = tmp_path / "cpu.max"
    if cpu_max is not None:
        cgroup.write_text(cpu_max)
    ran = threads(config(tmp_path, recipes), cgroup)
    assert ran.returncode == 0, ran
    assert ran.stdout.strip() == expected, ran
