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


def test_a_file_moved_aside_before_its_repository_is_put_back_into_it(tmp_path, restore):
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
    (tmp_path / "aside.txt").write_text(f"{snapshot}/weights.gguf|{aside}/0\n{repository}|{aside}/1\n")
    subprocess.run(
        ["sh", "-c", f"set -u\naside={aside}\n{restore}restore"],
        check=True,
        capture_output=True,
        text=True,
    )
    assert (snapshot / "weights.gguf").read_text() == "the weights"
    assert (snapshot / "config.json").exists()
    assert not (repository / "snapshots" / "b").exists()


@pytest.fixture(scope="module")
def imported() -> str:
    """The Job's import of a model, retried while Hugging Face limits its rate, as the chart renders it on the CPU."""
    (function,) = re.findall(
        r"^ *(imported\(\) \{\n.*?^ *\}\n)",
        rendered("download.yaml"),
        re.MULTILINE | re.DOTALL,
    )
    return function


@pytest.mark.parametrize(
    ("answers", "status", "waits"),
    [
        (["429", "503", "ok"], 0, [10, 20]),
        (["429"] * 9, 3, [10, 20, 40, 80]),
        (["no such file"], 1, []),
    ],
    ids=["rate-limited-then-imported", "rate-limited-throughout", "another-failure"],
)
def test_an_import_hugging_face_rate_limits_waits_and_tries_again_within_its_budget(
    tmp_path, imported, answers, status, waits
):
    (tmp_path / "answers").write_text("".join(f"{answer}\n" for answer in answers))
    lemonade = tmp_path / "bin" / "lemonade"
    lemonade.parent.mkdir()
    # As Lemonade's own import reports Hugging Face's refusals, one answer per run.
    lemonade.write_text(
        "#!/bin/sh\n"
        f'answer=$(head -n 1 "{tmp_path}/answers"); sed -i 1d "{tmp_path}/answers"\n'
        '[ "$answer" = ok ] && exit 0\n'
        'case $answer in 4*|5*) echo "Error pulling model: Hugging Face API returned status $answer for org/repo" ;;\n'
        '*) echo "Error pulling model: $answer" ;; esac\n'
        "exit 1\n"
    )
    lemonade.chmod(0o755)
    ran = subprocess.run(
        [
            "sh",
            "-c",
            f'set -eu\nsleep() {{ echo "$1" >> {tmp_path}/slept; }}\nrate_waited=0\n{imported}imported model.json',
        ],
        check=False,
        capture_output=True,
        text=True,
        env={"PATH": f"{lemonade.parent}:/usr/bin:/bin", "TMPDIR": str(tmp_path)},
    )
    assert ran.returncode == status, ran.stdout + ran.stderr
    slept = (tmp_path / "slept").read_text().split() if (tmp_path / "slept").exists() else []
    assert [int(s) for s in slept] == waits, ran.stdout
