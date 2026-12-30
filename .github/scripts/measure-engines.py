"""Measures one engine through the gateway, on the host it runs on: what it uses, then how fast it answers.

Resource use first: GPU memory (VRAM and GTT), GPU busy, and package power from the card's sysfs, and the engine pod's
CPU and memory from its cgroup, each at idle and under load, and its load time. Then speed, one request at a time: time
to the first token, prompt and decode tokens per second, and the pod's major page faults, for a short prompt with one
right answer, and a prompt of each of --lengths tokens, about, with a planted code to recall. The lengths, 256 new
tokens, and greedy decoding follow Plasm's own gfx1151 benchmark (bench_qwen4.py, on jgmelber/plasm's strix-halo-qwen4
branch), whose prompts are its own. Each figure is the mean, standard deviation, minimum, and maximum of --runs runs
after a warm-up, from the runs whose stream ends with [DONE] and no error, the resource readings too. It stops at a
failed run, which a replica may go on answering, names why, and exits 1. It prints plain tables, in a fixed order, as
findings on one host: the conditions, which it can't read, go in --note. Run it on the engine's host, which needs no
root: docs/playbooks/plasm.md, Measure it.
"""

import argparse
import datetime
import http.client
import json
import math
import pathlib
import platform
import secrets
import ssl
import statistics
import subprocess
import threading
import time
import urllib.error
import urllib.request
from typing import Self

SHORT = ("What is 17 times 23? Answer with the number only.", "391")
CODE = "PLUM-4417"
FILLER = "The harbor was quiet that morning, and the boats rocked gently against the old stone pier. "
# Each reading summed up: its row, its sample's name, its unit, and the unit's size in the sample's.
READINGS = [
    ("VRAM used", "mem_info_vram_used", "MiB", 2**20),
    ("GTT used", "mem_info_gtt_used", "MiB", 2**20),
    ("GPU busy", "gpu_busy_percent", "%", 1),
    ("Package power", "power", "W", 1e6),
    ("Pod memory (memory.current)", "memory_current", "MiB", 2**20),
    ("Pod RSS (anon + file_mapped)", "rss", "MiB", 2**20),
]


class Card:
    """A GPU's readings, from its sysfs device directory, each None where the card doesn't expose it."""

    def __init__(self, device: pathlib.Path | None) -> None:
        self.device = device
        hwmon = sorted(device.glob("hwmon/hwmon*")) if device else []
        self.power = next(
            (
                h / f
                for h in hwmon
                for f in ("power1_average", "power1_input")
                if (h / f).exists()
            ),
            None,
        )

    def read(self, name: str) -> float | None:
        path = (
            self.power
            if name == "power"
            else self.device / name
            if self.device
            else None
        )
        try:
            return float(path.read_text().split()[0]) if path else None
        except (OSError, ValueError):
            return None


class Pod:
    """The engine pod's cgroup, found by its UID, and its readings."""

    def __init__(self, namespace: str, name: str) -> None:
        self.namespace, self.name = namespace, name
        self.object = json.loads(
            subprocess.run(
                ["kubectl", "-n", namespace, "get", "pod", name, "-o", "json"],
                check=True,
                capture_output=True,
                text=True,
            ).stdout
        )
        uid = self.object["metadata"]["uid"]
        found = [
            p
            for spelled in (uid, uid.replace("-", "_"))
            for p in pathlib.Path("/sys/fs/cgroup").rglob(f"*pod{spelled}*")
            if (p / "cpu.stat").exists()
        ]
        self.cgroup = min(found, key=lambda p: len(p.parts)) if found else None

    def read(self, name: str) -> float | None:
        if self.cgroup is None:
            return None
        if name == "cpu_usec":
            stat = (self.cgroup / "cpu.stat").read_text()
            return float(
                next(
                    line.split()[1]
                    for line in stat.splitlines()
                    if line.startswith("usage_usec")
                )
            )
        if name == "memory_current":
            return float((self.cgroup / "memory.current").read_text())
        if name == "pgmajfault":
            stat = (self.cgroup / "memory.stat").read_text()
            return float(
                next(
                    line.split()[1]
                    for line in stat.splitlines()
                    if line.startswith("pgmajfault ")
                )
            )
        stat = dict(
            line.split()
            for line in (self.cgroup / "memory.stat").read_text().splitlines()
        )
        return float(stat["anon"]) + float(stat["file_mapped"])

    def load_seconds(self) -> float | None:
        """For a replica's pod, its server's container start to its readiness, from the pod's own status."""
        status = self.object["status"]
        started = (
            status["containerStatuses"][0]
            .get("state", {})
            .get("running", {})
            .get("startedAt")
        )
        ready = next(
            (
                c["lastTransitionTime"]
                for c in status.get("conditions", [])
                if c["type"] == "Ready"
            ),
            None,
        )
        if not (started and ready):
            return None
        return (
            datetime.datetime.fromisoformat(ready)
            - datetime.datetime.fromisoformat(started)
        ).total_seconds()


class Sampler:
    """Reads the card and the pod every half second, from start to stop, and sums up those outside failed runs."""

    def __init__(self, card: Card, pod: Pod | None) -> None:
        self.card, self.pod, self.samples, self.excluded, self.stopped = (
            card,
            pod,
            [],
            [],
            threading.Event(),
        )
        self.thread = threading.Thread(target=self.run, daemon=True)

    def run(self) -> None:
        while not self.stopped.wait(0.5):
            sample = {
                n: self.card.read(n)
                for n in (
                    "mem_info_vram_used",
                    "mem_info_gtt_used",
                    "gpu_busy_percent",
                    "power",
                )
            }
            if self.pod:
                sample |= {
                    n: self.pod.read(n) for n in ("cpu_usec", "memory_current", "rss")
                }
            self.samples.append((time.perf_counter(), sample))

    def __enter__(self) -> Self:
        self.thread.start()
        return self

    def __exit__(self, *_: object) -> None:
        self.stopped.set()
        self.thread.join()

    def exclude(self, start: float, end: float) -> None:
        """Leaves the samples from `start` to `end`, a failed run's, out of the summary."""
        self.excluded.append((start, end))

    def summary(self) -> dict[str, str]:
        """Each reading's peak and mean over the samples outside failed runs, and the pod's CPU, or "not exposed"."""
        kept = [
            (at, s)
            for at, s in self.samples
            if not any(start <= at <= end for start, end in self.excluded)
        ]
        summary = {}
        for row, name, unit, size in READINGS:
            values = [s[name] / size for _, s in kept if s.get(name) is not None]
            summary[row] = (
                f"{max(values):.1f} {unit} peak, {statistics.mean(values):.1f} mean"
                if values
                else "not exposed"
            )
        # Over each pair of consecutive samples that no failed run overlaps, so its CPU time counts nowhere.
        pairs = [
            (b[0] - a[0], b[1]["cpu_usec"] - a[1]["cpu_usec"])
            for a, b in zip(self.samples, self.samples[1:])
            if not any(start <= b[0] and a[0] <= end for start, end in self.excluded)
            and a[1].get("cpu_usec") is not None
            and b[1].get("cpu_usec") is not None
        ]
        seconds = sum(t for t, _ in pairs)
        summary["Pod CPU"] = (
            f"{sum(u for _, u in pairs) / 1e6 / seconds:.2f} cores mean"
            if seconds
            else "not exposed"
        )
        return summary


def ask(
    gateway: str,
    context: ssl.SSLContext,
    key: str,
    model: str,
    prompt: str,
    max_tokens: int,
) -> dict:
    """One streamed chat request, timed: to the first content, and to the end, with why it failed, if it did: an
    HTTP error, an error event, or a stream that ended without [DONE]."""
    body = {
        "model": model,
        # A prompt of its own from its first token, so no engine's prompt cache serves any of it.
        "messages": [
            {"role": "user", "content": f"Request {secrets.token_hex(8)}. {prompt}"}
        ],
        "max_tokens": max_tokens,
        "temperature": 0,
        "seed": 1,
        # Each answer as it comes, with no thinking first, which an engine that thinks would count as a slow first token.
        "chat_template_kwargs": {"enable_thinking": False},
        "stream": True,
        "stream_options": {"include_usage": True},
    }
    request = urllib.request.Request(
        f"{gateway.rstrip('/')}/v1/chat/completions",
        data=json.dumps(body).encode(),
        headers={"Authorization": f"Bearer {key}", "Content-Type": "application/json"},
    )
    sent, first, text, usage = time.perf_counter(), None, "", {}
    done, failure = False, None
    try:
        with urllib.request.urlopen(request, timeout=1800, context=context) as answer:
            for line in answer:
                if not line.startswith(b"data:"):
                    continue
                # SSE's field value, with or without the space after its colon.
                data = line[5:].strip()
                if data == b"[DONE]":
                    done = True
                    continue
                event = json.loads(data)
                if event.get("error") or event.get("type") == "error":
                    failure = (
                        failure or f"the engine sent an error event: {data.decode()}"
                    )
                usage = event.get("usage") or usage
                delta = "".join(
                    c.get("delta", {}).get("content") or ""
                    for c in event.get("choices", [])
                )
                if delta and first is None:
                    first = time.perf_counter()
                text += delta
    except urllib.error.HTTPError as error:
        failure = f"HTTP {error.code}: {error.read().decode(errors='replace').strip()}"
    except (OSError, http.client.HTTPException, json.JSONDecodeError) as error:
        failure = f"the request failed: {error!r}"
    if failure is None and not done:
        failure = "the stream ended without [DONE]"
    ended = time.perf_counter()
    first = first or ended
    completion = usage.get("completion_tokens", 0)
    # None where the clock saw no time pass, or there was no second token to time.
    return {
        "text": text,
        "ttft": first - sent,
        "prompt_tps": usage.get("prompt_tokens", 0) / (first - sent)
        if first > sent
        else None,
        "decode_tps": (completion - 1) / (ended - first)
        if completion > 1 and ended > first
        else None,
        "prompt_tokens": usage.get("prompt_tokens", 0),
        "failure": failure,
    }


def spread(values: list[float], unit: str) -> str:
    deviation = statistics.stdev(values) if len(values) > 1 else 0.0
    return f"{statistics.mean(values):.2f} {unit} (sd {deviation:.2f}, {min(values):.2f} to {max(values):.2f}, n={len(values)})"


def speed(results: dict[str, list[dict]]) -> list[list[str]]:
    """The speed table's rows: each figure from the runs that ended whole, and how many didn't."""
    rows = [
        [
            "Prompt",
            "Prompt tokens",
            "Right",
            "Failed",
            "Time to first token",
            "Prompt tok/s",
            "Decode tok/s",
            "Major faults",
        ]
    ]
    for name, answers in results.items():
        measured = [a for a in answers if a["failure"] is None]
        figures = [
            "none"
            if not measured
            else spread(timed, unit)
            if (timed := [a[k] for a in measured if a[k] is not None])
            else "too fast to measure"
            for k, unit in [
                ("ttft", "s"),
                ("prompt_tps", "tok/s"),
                ("decode_tps", "tok/s"),
            ]
        ]
        if not measured:
            faults = "none"
        elif all(a["faults"] is not None for a in measured):
            faults = spread([a["faults"] for a in measured], "faults")
        else:
            faults = "not exposed"
        rows.append(
            [
                name,
                str(measured[0]["prompt_tokens"]) if measured else "none",
                f"{sum(a['right'] for a in measured)}/{len(measured)}",
                f"{len(answers) - len(measured)}/{len(answers)}",
                *figures,
                faults,
            ]
        )
    return rows


def table(rows: list[list[str]]) -> str:
    widths = [max(len(r[i]) for r in rows) for i in range(len(rows[0]))]
    return "\n".join(
        "  ".join(c.ljust(w) for c, w in zip(r, widths, strict=True)).rstrip()
        for r in rows
    )


def measure(
    gateway: str,
    context: ssl.SSLContext,
    key: str,
    model: str,
    prompts: list[tuple[str, str, str]],
    runs: int,
    max_tokens: int,
    load: Sampler,
    pod: Pod | None,
) -> tuple[dict[str, list[dict]], list[str]]:
    """Each prompt's warm-up, then its runs, until a run fails: a replica may go on with a failed answer, which the next
    run would wait for and share the engine with, so the samples from the failure on count in no figure.

    Returns:
        Each prompt's runs, and why the failed one failed, if one did.
    """
    results = {name: [] for name, _, _ in prompts}
    for name, prompt, expected in prompts:
        for run in range(runs + 1):
            faults = pod.read("pgmajfault") if pod else None
            started = time.perf_counter()
            answer = ask(gateway, context, key, model, prompt, max_tokens)
            if answer["failure"]:
                load.exclude(started, math.inf)
                which = f"run {run}" if run else "warm-up"
                if run:
                    results[name].append(answer | {"right": False, "faults": None})
                return results, [f"{name}, {which}: {answer['failure']}"]
            if not run:
                continue
            answer["right"] = expected in answer["text"]
            after = pod.read("pgmajfault") if pod else None
            answer["faults"] = (
                after - faults if faults is not None and after is not None else None
            )
            results[name].append(answer)
    return results, []


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--gateway",
        required=True,
        help="the gateway's URL, such as https://localhost:13308",
    )
    parser.add_argument("--ca", required=True, help="the gateway's CA certificate")
    parser.add_argument(
        "--key-file",
        required=True,
        help="a file holding a key whose label the engine serves",
    )
    parser.add_argument(
        "--model", required=True, help="the model's name, as clients ask for it"
    )
    parser.add_argument(
        "--pod",
        help="the engine's pod, as namespace/name, for its CPU, memory, and load time",
    )
    parser.add_argument(
        "--card",
        type=pathlib.Path,
        help="the GPU's sysfs device directory, such as /sys/class/drm/card1/device",
    )
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--max-tokens", type=int, default=256)
    parser.add_argument(
        "--lengths",
        default="128,1024,4096,16000",
        help="the planted-code prompts' lengths, about, in tokens, separated by commas",
    )
    parser.add_argument("--idle-seconds", type=float, default=60)
    parser.add_argument(
        "--note",
        action="append",
        default=[],
        help="a condition the script can't read, such as a version",
    )
    args = parser.parse_args()

    context = ssl.create_default_context(cafile=args.ca)
    key = pathlib.Path(args.key_file).read_text().strip()
    card = Card(args.card)
    pod = Pod(*args.pod.split("/", 1)) if args.pod else None
    # About 18 tokens a filler sentence, and 40 for the code and the question.
    prompts = [("short", SHORT[0], SHORT[1])] + [
        (
            f"{length}",
            FILLER * max(0, (int(length) - 40) // 18)
            + f"Remember this code: {CODE}. What was the code? Answer with the code only.",
            CODE,
        )
        for length in args.lengths.split(",")
    ]

    print(f"Engine: {args.model}, through {args.gateway}, one request at a time")
    print(f"Host: Linux {platform.release()}, {time.strftime('%Y-%m-%d %H:%M %Z')}")
    gtt = card.read("mem_info_gtt_total")
    print(
        f"GPU: {args.card or 'none given'}, GTT total {f'{gtt / 2**30:.1f} GiB' if gtt else 'not exposed'}"
    )
    for note in args.note:
        print(f"Note: {note}")

    with Sampler(card, pod) as idle:
        time.sleep(args.idle_seconds)
    with Sampler(card, pod) as load:
        results, failures = measure(
            args.gateway,
            context,
            key,
            args.model,
            prompts,
            args.runs,
            args.max_tokens,
            load,
            pod,
        )

    loaded = pod.load_seconds() if pod else None
    print("\nResource use")
    rows = [
        [
            "Reading",
            f"Idle ({args.idle_seconds:.0f} s)",
            "Under load, outside failed runs",
        ]
    ]
    rows += [[k, v, load.summary()[k]] for k, v in idle.summary().items()]
    rows.append(
        [
            "Load time (container start to ready)",
            f"{loaded:.0f} s" if loaded is not None else "not read",
            "",
        ]
    )
    print(table(rows))
    print("\nSpeed, from the runs that ended whole")
    print(table(speed(results)))
    if failures:
        print(
            "\nThe failed run, in no figure above, after which it measured nothing more"
        )
        print("\n".join(failures))
        raise SystemExit("a run failed")


if __name__ == "__main__":
    main()
