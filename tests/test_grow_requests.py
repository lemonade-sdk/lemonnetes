"""grow-requests.py's numbers, on requests as the grow job logs them: a request counts in the first
part it ran during, and a pause lasts as long as its last failed request hung."""

import pathlib
import subprocess
import sys

SCRIPT = (
    pathlib.Path(__file__).parent.parent / ".github" / "scripts" / "grow-requests.py"
)


def summary(tmp_path, requests, marks):
    (tmp_path / "requests.log").write_text(
        "".join(f"{s} {e} {c}\n" for s, e, c in requests)
    )
    (tmp_path / "marks").write_text(
        "".join(f"{name} {at}\n" for name, at in marks.items())
    )
    ran = subprocess.run(
        [sys.executable, SCRIPT, tmp_path / "requests.log", tmp_path / "marks"],
        capture_output=True,
        text=True,
        check=False,
    )
    return ran.returncode, ran.stdout


def test_a_request_that_hung_into_the_shrink_counts_in_the_switch_for_as_long_as_it_hung(
    tmp_path,
):
    marks = {"switch": 100, "switched": 224, "shrink": 274, "shrunk": 291}
    requests = [(t, t + 0.1, "200") for t in range(90, 100)]
    requests += [(t, t + 0.1, "200") for t in range(100, 192)]
    # As on a real run: one request, started 92 s into the switch, hung until curl's 120 s limit.
    requests.append((192, 312, "000"))
    requests += [(t, t + 0.1, "200") for t in range(313, 330)]
    status, out = summary(tmp_path, requests, marks)
    assert status == 0, out
    assert "Pause 1: requests failed for 120.0 s, from 92 s into it." in out
    assert "The shrink took 17 s, with 0 requests, 0 failing" in out


def test_a_failure_outside_the_switch_fails_the_job(tmp_path):
    marks = {"switch": 100, "switched": 110, "shrink": 120, "shrunk": 130}
    requests = [(t, t + 0.1, "200") for t in range(90, 140)]
    requests[35] = (125, 125.1, "000")
    status, out = summary(tmp_path, requests, marks)
    assert status == 1
    assert "outside the switch to several hosts failed" in out


def test_a_request_in_flight_as_the_switch_starts_counts_in_the_switch(tmp_path):
    marks = {"switch": 100, "switched": 224, "shrink": 274, "shrunk": 291}
    requests = [(t, t + 0.1, "200") for t in range(80, 100)]
    # Sent just before the switch's mark, and hung until curl's 120 s limit.
    requests.append((99.98, 219.98, "000"))
    requests += [(t, t + 0.1, "200") for t in range(220, 330)]
    status, out = summary(tmp_path, requests, marks)
    assert status == 0, out
    assert "Pause 1: requests failed for 120.0 s, from 0 s into it." in out
    assert "No request failed." not in out
