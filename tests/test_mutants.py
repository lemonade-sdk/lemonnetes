"""mutants.sh's guard, which refuses a diff whose paths cargo-mutants would match to no Rust under crates/, its report,
which lists each mutant no test caught, and its run, which waits for a slow baseline."""

import os
import pathlib
import shutil
import subprocess

import pytest
from test_redact import BASH

SCRIPT = pathlib.Path(__file__).parent.parent / ".github" / "scripts" / "mutants.sh"
REPORT = SCRIPT.with_name("mutants-report.sh")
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


@pytest.mark.parametrize(
    ("outcome", "title"), [("missed", "Mutant missed"), ("timeout", "Mutant timed out")]
)
def test_each_mutant_missed_or_timed_out_is_listed_and_annotated(
    tmp_path, outcome, title
):
    out = tmp_path / "mutants.out"
    out.mkdir()
    line = "gateway/src/fields.rs:12:5: replace parse -> u8 with 0"
    (out / f"{outcome}.txt").write_text(line + "\n")
    summary = tmp_path / "summary.md"
    reported = subprocess.run(
        [BASH, str(REPORT), str(out), "0", "4"],
        env={**os.environ, "GITHUB_STEP_SUMMARY": str(summary)},
        capture_output=True,
        text=True,
        check=True,
    )

    assert line in summary.read_text(), summary.read_text()
    assert (
        f"::warning file=crates/gateway/src/fields.rs,line=12,title={title}::{line}"
        in reported.stdout
    ), reported.stdout


@pytest.mark.skipif(
    shutil.which("cargo-mutants") is None,
    reason="no cargo-mutants on PATH; the mutants job installs it",
)
def test_a_baseline_whose_tests_take_longer_than_15_s_is_tested_to_its_end(repo):
    crates = repo / "crates"
    (crates / "Cargo.toml").write_text(
        '[package]\nname = "seven"\nversion = "0.1.0"\nedition = "2024"\n'
    )
    lib = crates / "src" / "lib.rs"
    slow = (
        "\n#[test]\nfn seven_is_seven_however_long_it_takes() {\n    assert_eq!(seven(), 7);\n"
        "    std::thread::sleep(std::time::Duration::from_secs(20));\n}\n"
    )
    lib.write_text("pub fn seven() -> u8 {\n    7\n}\n" + slow)
    subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=crates, check=True)
    (crates / ".gitignore").write_text("target/\n")
    git(repo, "add", ".")
    git(repo, "commit", "-qm", "a crate")
    git(repo, "tag", "-f", "base")
    lib.write_text("pub fn seven() -> u8 {\n    3 + 4\n}\n" + slow)
    git(repo, "commit", "-qam", "edit")
    run = repo.parent / "run"
    run.mkdir()
    (repo / ".github" / "scripts").mkdir(parents=True)
    shutil.copy(REPORT, repo / ".github" / "scripts")

    mutants = subprocess.run(
        [BASH, str(SCRIPT), "0", "1", "base"],
        cwd=repo,
        env={
            **os.environ,
            "RUNNER_TEMP": str(run),
            "GITHUB_STEP_SUMMARY": str(run / "summary.md"),
        },
        capture_output=True,
        text=True,
        check=False,
    )

    assert mutants.returncode == 0, mutants.stdout + mutants.stderr
    out = run / "mutants-0" / "mutants.out"
    assert (out / "caught.txt").read_text().strip(), mutants.stdout
    assert not (out / "timeout.txt").read_text().strip(), mutants.stdout
