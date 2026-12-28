"""The Check workflow's e2e-flavors jobs, expanded from its matrix as GitHub expands one, for a pull request and nightly,
the jobs that wait for its build's targets, and CI's download shards, which by marker run every download test once.

GitHub's rule for `include`: an entry joins every original combination whose original values it doesn't change, and
becomes a combination of its own if it joins none. The matrix's values are flow lists, scalars, and `${{ }}`
expressions choosing on `inputs.full`, which is all this reads.
"""

import itertools
import json
import pathlib
import re
import subprocess
import sys

import pytest

WORKFLOW = pathlib.Path(__file__).parent.parent / ".github" / "workflows" / "check.yml"


def evaluate(value: str, full: bool):
    """A matrix value, with an expression of the form `inputs.full && 'a' || 'b'`, maybe in `fromJSON`, evaluated.

    Args:
        value: The value as the workflow writes it.
        full: The workflow's `inputs.full`, true nightly.

    Returns:
        The value: a string, or a list for a flow list or `fromJSON`.

    Raises:
        ValueError: An expression of another form.
    """
    expression = re.fullmatch(r"\$\{\{\s*(.*?)\s*\}\}", value)
    if not expression:
        if value.startswith("["):
            return [item.strip() for item in value.strip("[]").split(",")]
        return value
    text = expression.group(1)
    parsed = re.fullmatch(r"fromJSON\((.*)\)", text)
    chosen = re.fullmatch(
        r"inputs\.full && '([^']*)' \|\| '([^']*)'", parsed.group(1) if parsed else text
    )
    if not chosen:
        raise ValueError(f"an expression this test doesn't evaluate: {text}")
    picked = chosen.group(1) if full else chosen.group(2)
    return json.loads(picked) if parsed else picked


def jobs(workflow: str, job: str, full: bool) -> list[dict]:
    """The combinations GitHub runs for `job`'s matrix.

    Args:
        workflow: The workflow's text.
        job: The job's name, such as `e2e-flavors`.
        full: The workflow's `inputs.full`.

    Returns:
        Each combination, a dict of the matrix's keys.
    """
    block = re.search(rf"^  {job}:\n(.*?)^    \w", workflow, re.MULTILINE | re.DOTALL)
    block = re.search(
        r"^      matrix:\n((?: {8}.*\n|\s*\n)*)",
        workflow[block.start() :],
        re.MULTILINE,
    ).group(1)
    axes, include, entry = {}, [], None
    for line in block.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        key, value = (
            part.strip() for part in stripped.removeprefix("- ").split(":", 1)
        )
        if line.startswith(" " * 10):
            if stripped.startswith("- "):
                entry = {}
                include.append(entry)
            entry[key] = evaluate(value, full)
        elif key != "include":
            axes[key] = evaluate(value, full)
    originals = [
        dict(zip(axes, values)) for values in itertools.product(*axes.values())
    ]
    combinations = [dict(original) for original in originals]
    for entry in include:
        joined = False
        for original, combination in zip(originals, combinations):
            if all(
                original[key] == value
                for key, value in entry.items()
                if key in original
            ):
                combination.update(entry)
                joined = True
        if not joined:
            combinations.append(dict(entry))
    return combinations


def k0s(full: bool) -> list[tuple[str, str]]:
    """Each k0s job's shard and who installs, as `install-as` defaults to cluster-admin."""
    return [
        (job["shard"], job.get("install-as", "cluster-admin"))
        for job in jobs(WORKFLOW.read_text(), "e2e-flavors", full)
        if job["flavor"] == "k0s"
    ]


def test_a_pull_request_runs_k0s_smoke_as_a_namespace_admin():
    assert ("smoke", "namespace-admin") in k0s(full=False), k0s(full=False)


def test_nightly_installs_k0s_as_a_namespace_admin_and_as_a_cluster_admin():
    assert {by for _, by in k0s(full=True)} == {"namespace-admin", "cluster-admin"}, (
        k0s(full=True)
    )


@pytest.mark.parametrize(
    ("expression", "full", "value"),
    [
        ("${{ inputs.full && 'read' || 'smoke' }}", True, "read"),
        ("${{ inputs.full && 'read' || 'smoke' }}", False, "smoke"),
        (
            """${{ fromJSON(inputs.full && '["a", "b"]' || '["c"]') }}""",
            True,
            ["a", "b"],
        ),
        ("[kind, k0s]", False, ["kind", "k0s"]),
        ("namespace-admin", True, "namespace-admin"),
    ],
)
def test_the_expressions_the_matrix_uses_evaluate(expression, full, value):
    assert evaluate(expression, full) == value


def test_an_include_entry_joins_every_combination_it_doesn_t_change_or_stands_alone():
    workflow = """jobs:
  e:
    strategy:
      matrix:
        fruit: [apple, pear]
        animal: [cat, dog]
        include:
          - color: green
          - color: pink
            animal: cat
          - fruit: banana
    steps:
"""
    assert jobs(workflow, "e", full=False) == [
        {"fruit": "apple", "animal": "cat", "color": "pink"},
        {"fruit": "apple", "animal": "dog", "color": "green"},
        {"fruit": "pear", "animal": "cat", "color": "pink"},
        {"fruit": "pear", "animal": "dog", "color": "green"},
        {"fruit": "banana"},
    ]


def blocks(workflow: str) -> dict[str, str]:
    """Each job's text in the workflow.

    Args:
        workflow: The workflow's text.

    Returns:
        Each job's name, and its lines.
    """
    body = workflow.split("\njobs:\n", 1)[1]
    return {
        name: text
        for name, text in re.findall(
            r"^  ([a-z0-9-]+):\n(.*?)(?=^  [a-z0-9-]+:\n|\Z)",
            body,
            re.MULTILINE | re.DOTALL,
        )
    }


def test_each_job_with_the_build_s_files_waits_for_all_three_targets():
    workflow = WORKFLOW.read_text()
    downloading = {
        name for name, text in blocks(workflow).items() if "*download-build" in text
    }
    assert len(downloading) > 10, downloading
    for name in downloading:
        needs = re.search(r"^    needs: (.+)$", blocks(workflow)[name], re.MULTILINE)
        listed = needs and [n.strip() for n in needs.group(1).strip("[]").split(",")]
        assert listed and "build" in listed, (name, listed)
    assert [job["target"] for job in jobs(workflow, "build", full=False)] == [
        "images",
        "cli",
        "cli-windows",
    ]
    anchor = workflow.split("&download-build\n", 1)[1].split("\n\n", 1)[0]
    assert "pattern: build-*" in anchor and "merge-multiple: true" in anchor, anchor
    assert "name: build-${{ matrix.target }}" in blocks(workflow)["build"]


DOWNLOAD = pathlib.Path(__file__).parent / "e2e" / "test_download.py"
SHARDS = [
    "download_upgrade",
    "download_change",
    "download_files",
    "download_removal",
    "download_rollback",
]


def collected(markers: str | None) -> set[str]:
    """The download tests pytest collects.

    Args:
        markers: A `-m` expression, or `None` for every test.

    Returns:
        Their node IDs.
    """
    command = [
        sys.executable,
        "-m",
        "pytest",
        "--collect-only",
        "-q",
        "-p",
        "no:cacheprovider",
    ]
    command += [str(DOWNLOAD)] + (["-m", markers] if markers else [])
    listed = subprocess.run(
        command, check=False, capture_output=True, text=True, cwd=DOWNLOAD.parents[2]
    )
    assert listed.returncode in (0, 5), listed.stdout + listed.stderr
    return {line for line in listed.stdout.splitlines() if "::" in line}


def test_each_download_test_runs_in_exactly_one_shard():
    every = collected(None)
    shards = {marker: collected(marker) for marker in SHARDS}
    assert every and all(shards.values()), shards
    assert set().union(*shards.values()) == every, every - set().union(*shards.values())
    for (one, tests), (other, others) in itertools.combinations(shards.items(), 2):
        assert not tests & others, (one, other, tests & others)


@pytest.mark.parametrize(
    ("job", "full"), [("e2e-cpu", False), ("e2e-windows", False), ("e2e-flavors", True)]
)
def test_each_job_that_runs_the_download_tests_runs_every_shard(job, full):
    shards = {
        combination["shard"]
        for combination in jobs(WORKFLOW.read_text(), job, full)
        if combination["shard"].startswith("download")
    }
    assert shards == {marker.replace("_", "-") for marker in SHARDS}, shards
