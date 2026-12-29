"""The order of the chart's hooks after an install, upgrade, or rollback, as Helm runs them by weight."""

import re
import subprocess

from cluster import CHART

POST = ("post-install", "post-upgrade", "post-rollback")


def post_hooks() -> dict[str, list[tuple[int, str]]]:
    """Each post event's hooks with several hosts, as (weight, kind/name), from Helm's own render."""
    rendered = subprocess.run(
        ["helm", "template", "lemonade", str(CHART), "--namespace", "lemonade"]
        + ["-f", str(CHART / "tests/hosts-values.yaml")]
        + ["--set", "renderWithoutCluster=true"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    hooks: dict[str, list[tuple[int, str]]] = {event: [] for event in POST}
    for document in rendered.split("\n---\n"):
        events = re.search(r"^    helm\.sh/hook: (.+)$", document, re.MULTILINE)
        if not events:
            continue
        weight = re.search(
            r'^    helm\.sh/hook-weight: "?(-?\d+)"?$', document, re.MULTILINE
        )
        kind = re.search(r"^kind: (\S+)$", document, re.MULTILINE).group(1)
        name = re.search(r"^  name: (\S+)$", document, re.MULTILINE).group(1)
        for event in events.group(1).split(","):
            if event in hooks:
                hooks[event].append(
                    (int(weight.group(1)) if weight else 0, f"{kind}/{name}")
                )
    return hooks


def test_the_registry_record_commits_after_every_other_post_hook_succeeded():
    every = post_hooks()
    assert (10, "Job/lemonade-start") in every["post-install"]
    for event, hooks in every.items():
        (record,) = [
            weight for weight, name in hooks if name == "Job/lemonade-registry-record"
        ]
        later = [
            (weight, name)
            for weight, name in hooks
            if name != "Job/lemonade-registry-record" and weight >= record
        ]
        assert not later, (
            f"{event}: {later} run at or after the record's weight {record}"
        )
