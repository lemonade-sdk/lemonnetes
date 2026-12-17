"""release-version.py, which checks a release's version and finds the latest release, as CI runs it."""

import itertools
import pathlib
import subprocess
import sys

import pytest

SCRIPT = (
    pathlib.Path(__file__).parent.parent / ".github" / "scripts" / "release-version.py"
)
# In SemVer's order: v0.1.0-alpha came before the numbered alphas, and a release follows its alphas.
ORDERED = [
    "0.1.0-alpha",
    "0.1.0-alpha.1",
    "0.1.0-alpha.2",
    "0.1.0-alpha.10",
    "0.1.0",
    "0.1.1-alpha.1",
    "0.2.0",
]


def run(*args, stdin=""):
    return subprocess.run(
        [sys.executable, "-I", str(SCRIPT), *args],
        check=False,
        input=stdin,
        capture_output=True,
        text=True,
    )


@pytest.mark.parametrize("version", ORDERED)
def test_a_release_s_version_passes(version):
    assert run("check", version).returncode == 0


@pytest.mark.parametrize(
    "version",
    [
        "0.1.0-alpha.0",
        "0.1.0-alpha.01",
        "0.1.0-beta.1",
        "0.1.0-alpha.1.2",
        "1.0.0",
        "0.01.0",
        "0.1",
        "v0.1.0",
        "0.1.0-alpha.",
    ],
)
def test_another_version_fails_naming_the_shapes(version):
    result = run("check", version)
    assert result.returncode == 1
    assert f"::error::{version} isn't 0.MINOR.PATCH-alpha.N" in result.stdout


@pytest.mark.parametrize("earlier, later", list(itertools.pairwise(ORDERED)))
def test_each_version_comes_after_the_one_before(earlier, later):
    assert run("at-least", later, earlier).returncode == 0
    assert run("at-least", earlier, earlier).returncode == 0
    result = run("at-least", earlier, later)
    assert result.returncode == 1
    assert f"comes before the latest release, {later}" in result.stdout


def test_the_latest_release_is_the_highest_tag_by_precedence_not_by_sort_v():
    # sort -V puts 0.1.0 before its alphas, so it would call 0.1.0-alpha.10 the latest.
    tags = "".join(f"0123abcd\trefs/tags/v{v}\n" for v in reversed(ORDERED[:5]))
    tags += "0123abcd\trefs/tags/vnot-a-release\n"
    assert run("latest", stdin=tags).stdout == "0.1.0\n"
    assert (
        run(
            "latest", stdin="".join(f"0123abcd\trefs/tags/v{v}\n" for v in ORDERED[:4])
        ).stdout
        == "0.1.0-alpha.10\n"
    )
    assert run("latest", stdin="").stdout == ""


def test_at_least_refuses_a_version_that_isn_t_a_release_s():
    assert run("at-least", "0.1.0-beta", "0.1.0-alpha").returncode == 1
