"""mutants.sh's guard, which refuses a diff whose paths cargo-mutants would match to no Rust under crates/."""

import os
import pathlib
import subprocess

import pytest
from test_redact import BASH

SCRIPT = pathlib.Path(__file__).parent.parent / ".github" / "scripts" / "mutants.sh"
REFUSED = "::error title=Mutants::the diff names Rust files"
pytestmark = pytest.mark.skipif(
    BASH is None,
    reason="no bash but WSL's on PATH; CI's steps run the script with Git's",
)


def git(repo, *args):
    """Runs git in `repo`.

    Args:
        repo: The repository.
        *args: Git's arguments.

    Returns:
        What git printed.
    """
    return subprocess.run(
        ["git", "-C", str(repo), *args], check=True, capture_output=True, text=True
    ).stdout


@pytest.fixture
def repo(tmp_path):
    """A repository whose first commit holds two Rust files under crates/."""
    repo = tmp_path / "repo"
    (repo / "crates" / "src").mkdir(parents=True)
    git(repo.parent, "init", "-q", str(repo))
    git(repo, "config", "user.email", "alice@example.com")
    git(repo, "config", "user.name", "alice")
    (repo / "crates" / "src" / "a.rs").write_text("fn a() -> u8 {\n    1\n}\n")
    (repo / "crates" / "src" / "b.rs").write_text("fn b() -> u8 {\n    2\n}\n")
    git(repo, "add", ".")
    git(repo, "commit", "-q", "-m", "base")
    git(repo, "tag", "base")
    return repo


def guard(repo, diff=None):
    """Runs mutants.sh's guard against the base tag; cargo-mutants itself isn't needed for it.

    Args:
        repo: The repository.
        diff: A diff to give in place of the one the script makes.

    Returns:
        What the script printed.
    """
    run = repo.parent / "run"
    run.mkdir(exist_ok=True)
    return subprocess.run(
        [BASH, str(SCRIPT), "0", "4", "base", *([str(diff)] if diff else [])],
        cwd=repo,
        env={**os.environ, "RUNNER_TEMP": str(run)},
        capture_output=True,
        text=True,
        check=False,
    ).stdout


@pytest.mark.parametrize("change", ["edit", "rename", "mode", "delete"])
def test_a_change_git_patches_or_not_passes_the_guard(repo, change):
    a = repo / "crates" / "src" / "a.rs"
    if change == "edit":
        a.write_text("fn a() -> u8 {\n    3\n}\n")
        git(repo, "add", "crates/src/a.rs")
    elif change == "rename":
        git(repo, "mv", "crates/src/a.rs", "crates/src/c.rs")
    elif change == "mode":
        git(repo, "update-index", "--chmod=+x", "crates/src/a.rs")
    else:
        git(repo, "rm", "-q", "crates/src/a.rs")
    git(repo, "commit", "-qm", change)

    assert REFUSED not in guard(repo)


def test_a_diff_with_paths_from_the_root_is_refused(repo):
    (repo / "crates" / "src" / "a.rs").write_text("fn a() -> u8 {\n    3\n}\n")
    git(repo, "commit", "-qam", "edit")
    root = repo.parent / "root.diff"
    root.write_text(git(repo, "diff", "base...HEAD", "--", "crates/"))

    assert REFUSED in guard(repo, root)
