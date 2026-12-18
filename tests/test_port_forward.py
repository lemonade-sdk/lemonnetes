"""A port-forward that never listens stops with what it said, and stops what it started, though a process it started
holds its stderr open, as kubectl.exe holds the pipes of the Chocolatey shim that starts it on a Windows runner."""

import contextlib
import os
import signal
import subprocess
import sys
import time

import pytest
from conftest import listening

# Starts a sleeper that inherits its stderr, writes the sleeper's PID to the file it's given, and says it doesn't
# listen. "within" then waits on the sleeper, as the shim waits on kubectl.exe, so stopping its tree stops the sleeper.
# "away" exits, leaving the sleeper out of reach: in a session of its own on Linux, and on Windows, where taskkill /T
# walks the tree only from a living parent, an orphan; only the bounded read of its stderr ends the failure then.
FORWARD = """
import subprocess, sys
away = sys.argv[2] == "away"
held = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"], stderr=sys.stderr, start_new_session=away)
with open(sys.argv[1], "w") as pid:
    pid.write(str(held.pid))
print("Not forwarding", flush=True)
print("error: unable to listen", file=sys.stderr, flush=True)
if not away:
    held.wait()
"""


def running(pid: int) -> bool:
    """Whether a process runs.

    Args:
        pid: Its PID.

    Returns:
        Whether it runs.
    """
    if sys.platform == "win32":
        listed = subprocess.run(
            ["tasklist", "/FI", f"PID eq {pid}", "/NH"],
            capture_output=True,
            text=True,
            check=True,
        )
        return str(pid) in listed.stdout.split()
    listed = subprocess.run(
        ["ps", "-o", "stat=", "-p", str(pid)],
        capture_output=True,
        text=True,
        check=False,
    )
    # A stopped sleeper stays a zombie until its new parent reaps it.
    state = listed.stdout.strip()
    return state != "" and not state.startswith("Z")


@pytest.mark.parametrize("sleeper", ["away", "within"])
def test_a_forward_that_doesn_t_listen_fails_with_its_stderr_in_seconds(
    sleeper, tmp_path
):
    pid = tmp_path / "pid"
    started = time.monotonic()
    try:
        with (
            pytest.raises(pytest.fail.Exception) as failed,
            listening([sys.executable, "-c", FORWARD, str(pid), sleeper]),
        ):
            pass
        took = time.monotonic() - started
        assert "Not forwarding" in str(failed.value), failed.value
        assert "error: unable to listen" in str(failed.value), failed.value
        assert took < 30, f"the failure took {took:.0f} s"
        if sleeper == "within":
            deadline = time.monotonic() + 10
            while running(int(pid.read_text())):
                assert time.monotonic() < deadline, "the forward's sleeper still runs"
                time.sleep(0.2)
    finally:
        if pid.exists() and sys.platform == "win32":
            subprocess.run(
                ["taskkill", "/F", "/PID", pid.read_text()],
                capture_output=True,
                check=False,
            )
        elif pid.exists():
            with contextlib.suppress(ProcessLookupError):
                os.kill(int(pid.read_text()), signal.SIGKILL)
