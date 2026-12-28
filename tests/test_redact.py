"""The filter CI runs Rancher Desktop's logs through before printing or uploading them."""

import pathlib
import subprocess

import pytest
from conftest import BASH, NEEDS_BASH

SCRIPT = (
    pathlib.Path(__file__).parent.parent
    / ".github"
    / "scripts"
    / "redact-credentials.sh"
)
SECRET = "PRIVATE_SUFFIX"
REDACTED = "<a line naming a credential, redacted>"
pytestmark = NEEDS_BASH


@pytest.mark.parametrize(
    "line",
    [
        'Wrote docker config: {"auths":{"https://index.docker.io/v1/":{"auth":"Zm9v'
        + SECRET
        + '"}}}',
        '{"password":"prefix\\"' + SECRET + '"}',
        '{\\"auths\\":{\\"x\\":{\\"auth\\":\\"ab\\\\\\"' + SECRET + '\\"}}}',
        "{ auth: 'abc\\'" + SECRET + "' }",
        '{"identitytoken": "a\\\\' + SECRET + '"}',
        "registrytoken: " + SECRET,
    ],
)
def test_a_line_naming_a_credential_is_replaced_whatever_its_escaping(line):
    log = f"before\n{line}\nafter\n"

    filtered = subprocess.run(
        [BASH, str(SCRIPT)], input=log, capture_output=True, text=True, check=True
    ).stdout

    assert SECRET not in filtered
    assert filtered == f"before\n{REDACTED}\nafter\n"


def test_files_are_filtered_in_place_and_other_lines_kept(tmp_path):
    log = tmp_path / "background.log"
    log.write_text('starting\n{"password":"a\\"' + SECRET + '"}\nready\n')

    subprocess.run([BASH, str(SCRIPT), str(log)], check=True)

    assert log.read_text() == f"starting\n{REDACTED}\nready\n"
