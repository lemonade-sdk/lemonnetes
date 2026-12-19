"""CI's download shards, by marker, run every download test once, and each job that runs them runs every shard."""

import itertools
import pathlib
import subprocess
import sys

import pytest
from test_check_matrix import WORKFLOW, jobs

DOWNLOAD = pathlib.Path(__file__).parent / "e2e" / "test_download.py"
SHARDS = [
    "download_upgrade",
    "download_change",
    "download_files",
    "download_removal",
    "download_rollback",
]


def collected(markers: str | None) -> set[str]:
    """The download tests pytest collects.

    Args:
        markers: A `-m` expression, or `None` for every test.

    Returns:
        Their node IDs.
    """
    command = [
        sys.executable,
        "-m",
        "pytest",
        "--collect-only",
        "-q",
        "-p",
        "no:cacheprovider",
    ]
    command += [str(DOWNLOAD)] + (["-m", markers] if markers else [])
    listed = subprocess.run(
        command, check=False, capture_output=True, text=True, cwd=DOWNLOAD.parents[2]
    )
    assert listed.returncode in (0, 5), listed.stdout + listed.stderr
    return {line for line in listed.stdout.splitlines() if "::" in line}


def test_each_download_test_runs_in_exactly_one_shard():
    every = collected(None)
    shards = {marker: collected(marker) for marker in SHARDS}
    assert every and all(shards.values()), shards
    assert set().union(*shards.values()) == every, every - set().union(*shards.values())
    for (one, tests), (other, others) in itertools.combinations(shards.items(), 2):
        assert not tests & others, (one, other, tests & others)


@pytest.mark.parametrize(
    ("job", "full"), [("e2e-cpu", False), ("e2e-windows", False), ("e2e-flavors", True)]
)
def test_each_job_that_runs_the_download_tests_runs_every_shard(job, full):
    shards = {
        combination["shard"]
        for combination in jobs(WORKFLOW.read_text(), job, full)
        if combination["shard"].startswith("download")
    }
    assert shards == {marker.replace("_", "-") for marker in SHARDS}, shards
