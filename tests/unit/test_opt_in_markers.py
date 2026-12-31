"""The end-to-end tests that run only when asked: without their option, they're skipped, whatever else is set."""

import os
import subprocess
import sys

from conftest import ROOT


def test_the_npu_test_is_skipped_without_npu_model_even_with_no_install_to_reach() -> None:
    env = {k: v for k, v in os.environ.items() if k not in ("OPENAI_BASE_URL", "OPENAI_API_KEY")}
    run = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", "tests/e2e/test_npu.py"],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert run.returncode == 0, run.stdout + run.stderr
    assert "1 skipped" in run.stdout, run.stdout
