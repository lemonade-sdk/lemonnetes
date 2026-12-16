"""CI's two download shards, by marker, run every download test once."""

import pathlib
import subprocess
import sys

DOWNLOAD = pathlib.Path(__file__).parent / "e2e" / "test_download.py"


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
    upgrade = collected("download_upgrade")
    change = collected("download_change")
    assert every and upgrade and change
    assert upgrade | change == every, every - upgrade - change
    assert not upgrade & change, upgrade & change
