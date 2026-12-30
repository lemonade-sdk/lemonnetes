"""The download Job's put-back of what it moved aside, as the chart renders it, on real files."""

import re
import subprocess
import sys

import pytest
from conftest import rendered

pytestmark = pytest.mark.skipif(
    sys.platform == "win32",
    reason="the download Job runs in Lemonade's Linux image, under sh",
)


@pytest.fixture(scope="module")
def restore() -> str:
    """The Job's restore function, as the chart renders it on the CPU."""
    (function,) = re.findall(
        r"^ *(restore\(\) \{\n.*?^ *\}\n)",
        rendered("download.yaml"),
        re.MULTILINE | re.DOTALL,
    )
    return function


def test_a_file_moved_aside_before_its_repository_is_put_back_into_it(
    tmp_path, restore
):
    repository = tmp_path / "hub" / "models--org--repo"
    snapshot = repository / "snapshots" / "a"
    snapshot.mkdir(parents=True)
    (snapshot / "weights.gguf").write_text("the weights")
    (snapshot / "config.json").write_text("{}")
    aside = tmp_path / "aside"
    aside.mkdir()
    # As the Job moves one role's file that differs from its pin, then the repository another role pins to a new
    # revision, and the download that follows fails after it made the repository again.
    (snapshot / "weights.gguf").rename(aside / "0")
    repository.rename(aside / "1")
    (repository / "snapshots" / "b").mkdir(parents=True)
    (tmp_path / "aside.txt").write_text(
        f"{snapshot}/weights.gguf|{aside}/0\n{repository}|{aside}/1\n"
    )
    subprocess.run(
        ["sh", "-c", f"set -u\naside={aside}\n{restore}restore"],
        check=True,
        capture_output=True,
        text=True,
    )
    assert (snapshot / "weights.gguf").read_text() == "the weights"
    assert (snapshot / "config.json").exists()
    assert not (repository / "snapshots" / "b").exists()
