"""The ROCm family check, which stops a ROCm host's Lemonade or build Job when a GPU it sees isn't of
its kind's family, run on a system-info Lemonade recorded on a real Strix Halo.

fixtures/system-info-strix-halo.json is the response to GET /v1/system-info in Lemonade
v2026.50.10's docs/tools/api_examples_cache.json, cut to the fields shown there.
"""

import pathlib
import re
import shutil
import subprocess

import pytest

ROOT = pathlib.Path(__file__).parent.parent
TEMPLATES = ROOT / "deploy" / "chart" / "lemonnetes" / "templates"
SYSTEM_INFO = (
    pathlib.Path(__file__).parent / "fixtures" / "system-info-strix-halo.json"
).read_text()
pytestmark = pytest.mark.skipif(
    shutil.which("perl") is None, reason="no perl, which Lemonade's image runs it with"
)


@pytest.mark.parametrize("template", ["deployment.yaml", "build.yaml"])
def test_the_family_check_reads_each_amd_gpus_family_and_no_other_devices(template):
    # The one reader of the GPUs' families; deployment.yaml has another, of the loaded models.
    reader = [
        program
        for program in re.findall(
            r"perl -MJSON::PP -0777 -ne '([^']+)'", (TEMPLATES / template).read_text()
        )
        if "{family}" in program
    ]
    assert len(reader) == 1, reader
    families = subprocess.run(
        ["perl", "-MJSON::PP", "-0777", "-ne", reader[0]],
        input=SYSTEM_INFO,
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    assert families == "gfx1151"
