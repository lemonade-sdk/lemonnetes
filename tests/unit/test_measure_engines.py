"""How measure-engines.py counts a streamed answer: a run counts only if its stream ends with [DONE] and no error."""

import http.server
import importlib.util
import ssl
import threading
from collections.abc import Iterator

import pytest
from conftest import ROOT

SCRIPT = ROOT / ".github" / "scripts" / "measure-engines.py"
SPEC = importlib.util.spec_from_file_location("measure_engines", SCRIPT)
measure_engines = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(measure_engines)

CONTENT = b'data: {"choices": [{"delta": {"content": "PLUM-4417"}}]}\n\n'
USAGE = b'data: {"choices": [], "usage": {"prompt_tokens": 40, "completion_tokens": 3}}\n\n'
DONE = b"data: [DONE]\n\n"


@pytest.fixture
def engine(request: pytest.FixtureRequest) -> Iterator[str]:
    """A server that answers every chat request with the stream `request.param`, or with None, drops it unanswered."""

    class Streams(http.server.BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            self.rfile.read(int(self.headers["Content-Length"]))
            if request.param is None:
                self.close_connection = True
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            self.wfile.write(request.param)

        def log_message(self, *_: object) -> None:
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Streams)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    yield f"http://127.0.0.1:{server.server_port}"
    server.shutdown()
    thread.join()


@pytest.mark.parametrize(
    ("engine", "failure"),
    [
        (CONTENT + USAGE + DONE, None),
        (CONTENT + USAGE, "the stream ended without [DONE]"),
        (CONTENT + DONE, "the engine reported no token counts"),
        (
            CONTENT + b'data: {"error": {"code": 500, "message": "failed", "type": "server_error"}}\n\n' + DONE,
            "the engine sent an error event",
        ),
        (
            CONTENT + b'event: error\ndata: {"type": "error", "error": {"type": "api_error"}}\n\n' + DONE,
            "the engine sent an error event",
        ),
    ],
    indirect=["engine"],
)
def test_a_run_counts_only_once_its_stream_ends_with_done_and_no_error(engine: str, failure: str | None) -> None:
    answer = measure_engines.ask(engine, ssl.create_default_context(), "key", "model", "prompt", 8)
    assert "PLUM-4417" in answer["text"]
    if failure is None:
        assert answer["failure"] is None
    else:
        assert answer["failure"].startswith(failure), answer["failure"]


def test_a_failed_run_shows_in_the_table_and_in_no_figure() -> None:
    measured = {
        "prompt_tokens": 40,
        "right": True,
        "ttft": 1.0,
        "prompt_tps": 40.0,
        "decode_tps": 10.0,
        "faults": None,
        "failure": None,
    }
    failed = {
        **measured,
        "ttft": 100.0,
        "failure": "the stream ended without [DONE]",
    }
    rows = measure_engines.speed({"short": [measured, failed]})
    assert rows[0][2:4] == ["Right", "Failed"]
    short = rows[1]
    assert short[2:4] == ["1/1", "1/2"]
    assert short[4].startswith("1.00 s (sd 0.00, 1.00 to 1.00, n=1)"), short
    every = measure_engines.speed({"short": [failed]})[1]
    assert every[2:] == ["0/0", "1/1", "none", "none", "none", "none"], every


@pytest.mark.parametrize(
    ("engine", "failure"),
    [
        (CONTENT + b'data: {"choices": [{"delta"\n\n', "the request failed"),
        (None, "the request failed"),
    ],
    indirect=["engine"],
)
def test_a_broken_stream_or_a_dropped_connection_is_a_failed_run(engine: str, failure: str) -> None:
    answer = measure_engines.ask(engine, ssl.create_default_context(), "key", "model", "prompt", 8)
    assert answer["failure"].startswith(failure), answer["failure"]


def test_a_failed_runs_samples_count_in_no_resource_figure() -> None:
    sampler = measure_engines.Sampler(measure_engines.Card(None), None)
    sampler.samples = [
        (1.0, {"gpu_busy_percent": 10.0}),
        (2.0, {"gpu_busy_percent": 90.0}),
        (3.0, {"gpu_busy_percent": 20.0}),
    ]
    sampler.exclude(1.5, 2.5)
    assert sampler.summary()["GPU busy"] == "20.0 % peak, 15.0 mean"


def test_a_run_too_fast_for_the_clock_has_no_rate_and_counts_in_no_mean() -> None:
    run = {
        "prompt_tokens": 40,
        "right": True,
        "ttft": 0.0,
        "prompt_tps": None,
        "decode_tps": None,
        "faults": None,
        "failure": None,
    }
    timed = {**run, "ttft": 1.0, "prompt_tps": 40.0, "decode_tps": 10.0}
    assert measure_engines.speed({"short": [run]})[1][5:7] == [
        "too fast to measure",
        "too fast to measure",
    ]
    rates = measure_engines.speed({"short": [run, timed]})[1][5:7]
    assert rates == [
        "40.00 tok/s (sd 0.00, 40.00 to 40.00, n=1)",
        "10.00 tok/s (sd 0.00, 10.00 to 10.00, n=1)",
    ]


def test_cpu_time_across_a_failed_run_counts_in_no_mean() -> None:
    sampler = measure_engines.Sampler(measure_engines.Card(None), None)
    sampler.samples = [
        (0.0, {"cpu_usec": 0.0}),
        (1.0, {"cpu_usec": 1e6}),
        (1.5, {"cpu_usec": 9e6}),
    ]
    sampler.exclude(1.1, 1.3)
    assert sampler.summary()["Pod CPU"] == "1.00 cores mean"


@pytest.mark.parametrize("engine", [CONTENT + USAGE], indirect=True)
def test_the_benchmark_stops_at_a_failed_run_whose_answer_may_still_run(
    engine: str,
) -> None:
    load = measure_engines.Sampler(measure_engines.Card(None), None)
    prompts = [("short", "prompt", "PLUM-4417"), ("128", "prompt", "PLUM-4417")]
    results, failures = measure_engines.measure(
        engine, ssl.create_default_context(), "key", "model", prompts, 3, 8, load, None
    )
    assert results == {"short": [], "128": []}
    assert failures == ["short, warm-up: the stream ended without [DONE]"]
    assert load.excluded[0][1] == float("inf")


@pytest.mark.parametrize(
    ("engine", "failure"),
    [
        ((CONTENT + USAGE).replace(b"data: ", b"data:") + b"data:[DONE]\n\n", None),
        (
            CONTENT + b'data:{"error": {"message": "failed"}}\n\n' + DONE,
            "the engine sent an error event",
        ),
    ],
    indirect=["engine"],
)
def test_a_data_field_counts_with_or_without_its_space(engine: str, failure: str | None) -> None:
    answer = measure_engines.ask(engine, ssl.create_default_context(), "key", "model", "prompt", 8)
    assert "PLUM-4417" in answer["text"]
    if failure is None:
        assert answer["failure"] is None, answer["failure"]
    else:
        assert answer["failure"].startswith(failure), answer["failure"]


@pytest.mark.parametrize(
    ("engine", "right"),
    [
        (b'data: {"choices": [{"delta": {"content": "391"}}]}\n\n' + USAGE + DONE, True),
        (b'data: {"choices": [{"delta": {"content": " **391**."}}]}\n\n' + USAGE + DONE, True),
        (b'data: {"choices": [{"delta": {"content": "3910"}}]}\n\n' + USAGE + DONE, False),
        (b'data: {"choices": [{"delta": {"content": "not 391; the answer is 392"}}]}\n\n' + USAGE + DONE, False),
    ],
    indirect=["engine"],
)
def test_an_answer_is_right_only_when_it_is_the_answer_alone(engine: str, right: bool) -> None:
    load = measure_engines.Sampler(measure_engines.Card(None), None)
    results, failures = measure_engines.measure(
        engine, ssl.create_default_context(), "key", "model", [("short", "prompt", "391")], 1, 8, load, None
    )
    assert failures == []
    assert results["short"][0]["right"] is right


@pytest.mark.parametrize(
    ("engine", "failure"),
    [
        (
            CONTENT + b'data: {"choices": [], "usage": {"total_tokens": 43}}\n\n' + DONE,
            "the engine reported no token counts",
        ),
        (
            CONTENT + b'data: {"choices": [], "usage": {"prompt_tokens": null, "completion_tokens": 3}}\n\n' + DONE,
            "the engine reported no token counts",
        ),
        # An earlier failure stays the reason, and counts that aren't numbers still count in no rate.
        (
            CONTENT
            + b'data: {"error": {"type": "server_error"}, "usage": {"prompt_tokens": "40", "completion_tokens": 3}}\n\n'
            + DONE,
            "the engine sent an error event",
        ),
    ],
    indirect=["engine"],
)
def test_a_usage_with_no_token_counts_is_a_failed_run(engine: str, failure: str) -> None:
    answer = measure_engines.ask(engine, ssl.create_default_context(), "key", "model", "prompt", 8)
    assert answer["failure"] is not None
    assert answer["failure"].startswith(failure), answer["failure"]
