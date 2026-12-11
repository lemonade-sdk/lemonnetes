"""catalog-pins.py's comparison and reupload gate, on Hugging Face's answers as recorded.

The headers are those Hugging Face answered for two pinned files at their recorded commits, on
2026-12-11: Qwen3-0.6B's GGUF, in LFS, and Kokoro's index.json, outside it. The catalog job and
the nightly run check every pin against Hugging Face live.
"""

import importlib.util
import pathlib

import pytest

SCRIPT = (
    pathlib.Path(__file__).parent.parent / ".github" / "scripts" / "catalog-pins.py"
)
# catalog-pins.py is a script, by its hyphenated name, so it loads from its path.
SPEC = importlib.util.spec_from_file_location("catalog_pins", SCRIPT)
catalog_pins = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(catalog_pins)

GGUF = catalog_pins.Pin(
    "unsloth/Qwen3-0.6B-GGUF",
    "Qwen3-0.6B-Q4_0.gguf",
    382156480,
    "33bcc57074ec7b6eada5a90651ee546ec0c2b271002c22baf9f1b2dd1e8f75cb",
    "50968a4468ef4233ed78cd7c3de230dd1d61a56b",
)
GGUF_HEADERS = {
    "x-repo-commit": "50968a4468ef4233ed78cd7c3de230dd1d61a56b",
    "x-linked-size": "382156480",
    "x-linked-etag": '"33bcc57074ec7b6eada5a90651ee546ec0c2b271002c22baf9f1b2dd1e8f75cb"',
    "x-xet-hash": "a966cf9a6e5e8d068e83809f58758172043ee837e1e32469173317d87a0b4347",
}
INDEX = catalog_pins.Pin(
    "mikkoph/kokoro-onnx",
    "index.json",
    96,
    "c2fb8a8173680fed91dba2b15d835e5b90630ded75953f40d23f9cefe76ceb75",
    "abf6e2a176872a599e992bd9cf38b370d0eea9e3",
)
INDEX_HEADERS = {
    "x-repo-commit": "abf6e2a176872a599e992bd9cf38b370d0eea9e3",
    "x-linked-size": "96",
    "x-linked-etag": '"0fb79f4ec8daff3b6431bcc2e2faa6434f923c6f"',
}
INDEX_BODY = b'{\n    "model_name": "kokoro",\n    "model": "kokoro-v1.0.onnx",\n    "voices": "voices-v1.0.bin"\n}'


def unread():
    pytest.fail("read a file whose headers give its SHA-256")


def edited(pin, **changes):
    return catalog_pins.Pin(
        **{
            "repo": pin.repo,
            "path": pin.path,
            "size": pin.size,
            "sha256": pin.sha256,
            "revision": pin.revision,
            **changes,
        }
    )


def test_a_pin_matches_hugging_faces_answer_at_its_commit():
    assert GGUF.refusal(GGUF_HEADERS, unread) is None
    assert INDEX.refusal(INDEX_HEADERS, lambda: INDEX_BODY) is None


def test_a_pin_one_character_off_is_refused():
    off = edited(GGUF, sha256=GGUF.sha256[:-1] + "a")
    assert "SHA-256 33bcc570" in off.refusal(GGUF_HEADERS, unread)
    off = edited(INDEX, sha256=INDEX.sha256[:-1] + "4")
    assert "SHA-256 c2fb8a81" in off.refusal(INDEX_HEADERS, lambda: INDEX_BODY)


def test_another_size_or_commit_is_refused():
    assert "bytes" in edited(GGUF, size=GGUF.size + 1).refusal(GGUF_HEADERS, unread)
    other = "0" * 40
    assert "commit" in edited(GGUF, revision=other).refusal(GGUF_HEADERS, unread)


def test_a_file_outside_lfs_is_checked_by_its_bytes_not_its_git_sha1():
    changed = INDEX_BODY.replace(b"kokoro", b"kokorO", 1)
    assert "SHA-256" in INDEX.refusal(INDEX_HEADERS, lambda: changed)


def test_a_file_in_lfs_recorded_as_small_is_refused_by_its_headers_unread():
    small = edited(GGUF, size=INDEX.size)
    assert "382156480 bytes" in small.refusal(GGUF_HEADERS, unread)


def test_a_file_outside_lfs_past_the_read_limit_is_refused(tmp_path):
    big = tmp_path / "index.json"
    big.write_bytes(b" " * (2 * catalog_pins.MAX_READ))
    _, body = catalog_pins.HuggingFace().answer(
        big.as_uri(), "GET", True, catalog_pins.MAX_READ + 1
    )
    assert len(body) == catalog_pins.MAX_READ + 1
    assert "over" in INDEX.refusal(INDEX_HEADERS, lambda: body)


def test_a_change_of_a_pins_recorded_commit_alone_is_checked():
    moved = edited(GGUF, revision="0" * 40)
    base = {(GGUF.repo, GGUF.path): GGUF, (INDEX.repo, INDEX.path): INDEX}
    head = {(GGUF.repo, GGUF.path): moved, (INDEX.repo, INDEX.path): INDEX}
    assert catalog_pins.changes(base, head) == [(GGUF, moved)]
    assert catalog_pins.changes(base, base) == []
    assert catalog_pins.changes({}, {(GGUF.repo, GGUF.path): GGUF}) == [(None, GGUF)]


def test_pins_read_each_used_file_with_the_commit_of_its_repository():
    record = {
        "repositories": {
            GGUF.repo: {GGUF.path: [GGUF.size, GGUF.sha256], "other.gguf": None},
            "gated/repo": None,
        },
        "revisions": {GGUF.repo: GGUF.revision},
    }
    (pin,) = catalog_pins.pins(record).values()
    assert (pin.repo, pin.path, pin.size, pin.sha256, pin.revision) == (
        GGUF.repo,
        GGUF.path,
        GGUF.size,
        GGUF.sha256,
        GGUF.revision,
    )


def test_a_new_sha256_under_an_old_name_needs_a_line_with_its_reason():
    new = edited(GGUF, sha256="f" * 64)
    changed = [(GGUF, new), (None, INDEX)]
    assert catalog_pins.reuploads(changed, "") == [(GGUF, new)]
    assert catalog_pins.reuploads(changed, f"{new} {new.sha256}\n") == [(GGUF, new)]
    allowed = f"# reuploads\n{new} {new.sha256} unsloth fixed the chat template\n"
    assert catalog_pins.reuploads(changed, allowed) == []
    assert catalog_pins.reuploads(changed, f"{new} {GGUF.sha256} why\n") == [
        (GGUF, new)
    ]
