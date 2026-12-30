"""Checks the catalog's pins against Hugging Face, apart from catalog.py, which wrote them.

catalog.py pins each file by the SHA-256 Hugging Face's tree listing gives at a commit it records.
This asks Hugging Face again through another path, the file's download URL at that commit, whose
answer names the commit, the file's size, and, for a file in LFS, its SHA-256; a file outside LFS,
of 1 MiB at most, it downloads and hashes. With --base, it checks only the pins added or changed
since that commit, a changed recorded commit alone included, prints each changed pin's commit for
the reviewer, and refuses a new SHA-256 for a file that already had one, the swap of a file under
its old name, unless catalog-reuploads.txt allows it.
"""

import argparse
import collections.abc
import hashlib
import json
import os
import pathlib
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[2]
RECORD = ".github/scripts/catalog-inputs.json"
ALLOWED = ROOT / ".github" / "catalog-reuploads.txt"
FILE = "https://huggingface.co/{repo}/resolve/{revision}/{path}"
COMMITS = "https://huggingface.co/api/models/{repo}/commits/{revision}"
RETRIED = (429, 500, 502, 503, 504)
# The most of a file outside LFS read to hash it: Hugging Face keeps any larger file in LFS.
MAX_READ = 1 << 20


class Pin:
    """A file's pin in the record: its repository, path, size, SHA-256, and the commit it was
    listed at."""

    def __init__(
        self, repo: str, path: str, size: int, sha256: str, revision: str | None
    ) -> None:
        self.repo = repo
        self.path = path
        self.size = size
        self.sha256 = sha256
        self.revision = revision

    def __str__(self) -> str:
        return f"{self.repo}:{self.path}"

    def refusal(
        self, headers: dict[str, str], read: collections.abc.Callable[[], bytes]
    ) -> str | None:
        """Why Hugging Face's answer for this file at its commit doesn't match the pin, if it
        doesn't. A file in LFS is checked by the size and SHA-256 its headers give, without
        reading it; one outside LFS, whose headers give its git blob's SHA-1, by its bytes.

        Args:
            headers: The answer's headers, by lowercase name.
            read: Reads the file outside LFS, up to one byte past `MAX_READ`.

        Returns:
            The reason, or `None` when the commit, size, and SHA-256 all match.
        """
        commit = headers.get("x-repo-commit")
        if commit != self.revision:
            return f"{self}: Hugging Face answered for commit {commit}, not the recorded {self.revision}"
        linked = headers.get("x-linked-etag", "").removeprefix("W/").strip('"')
        if len(linked) == 64:
            size = int(headers.get("x-linked-size", "-1"))
            sha256 = linked
        else:
            body = read()
            if len(body) > MAX_READ:
                return f"{self}: outside LFS, and over {MAX_READ} bytes, which Hugging Face keeps in LFS"
            size = len(body)
            sha256 = hashlib.sha256(body).hexdigest()
        if size != self.size:
            return f"{self}: {size} bytes at {self.revision}, but pinned at {self.size}"
        if sha256 != self.sha256:
            return (
                f"{self}: SHA-256 {sha256} at {self.revision}, but pinned {self.sha256}"
            )
        return None


def pins(record: dict) -> dict[tuple[str, str], Pin]:
    """The record's pinned files.

    Args:
        record: catalog-inputs.json's contents.

    Returns:
        Each pin, by repository and path.
    """
    revisions = record.get("revisions", {})
    return {
        (repo, path): Pin(repo, path, size, sha256, revisions.get(repo))
        for repo, files in record["repositories"].items()
        for path, pinned in (files or {}).items()
        if pinned is not None
        for size, sha256 in [pinned]
    }


def changes(
    base: dict[tuple[str, str], Pin], head: dict[tuple[str, str], Pin]
) -> list[tuple[Pin | None, Pin]]:
    """The pins `head` adds, or changes from `base` in size, SHA-256, or recorded commit.

    Args:
        base: The pins before.
        head: The pins after.

    Returns:
        Each such pin, after the one it replaces, or `None` for a new file.
    """
    return [
        (base.get(key), pin)
        for key, pin in head.items()
        if key not in base
        or (base[key].size, base[key].sha256, base[key].revision)
        != (pin.size, pin.sha256, pin.revision)
    ]


def reuploads(
    changed: list[tuple[Pin | None, Pin]], allowed: str
) -> list[tuple[Pin, Pin]]:
    """The changed pins that give a file a new SHA-256 under the path it had, which the allow
    file doesn't list.

    Args:
        changed: Each changed or added pin, after the one it replaces, or `None` for a new file.
        allowed: The allow file's text: per line, a repository and path as `repo:path`, the new
            SHA-256, and the reason, apart from blank lines and comments.

    Returns:
        Each such pin, after the one it replaces.
    """
    listed = set()
    for line in allowed.splitlines():
        words = line.split(maxsplit=2)
        if line.strip() and not line.lstrip().startswith("#") and len(words) == 3:
            listed.add((words[0], words[1]))
    return [
        (old, new)
        for old, new in changed
        if old is not None
        and old.sha256 != new.sha256
        and (str(new), new.sha256) not in listed
    ]


class HuggingFace:
    """Hugging Face's answers, with retries while it's busy."""

    def __init__(self) -> None:
        self.unredirected = urllib.request.build_opener(Unredirected())
        self.redirected = urllib.request.build_opener()

    def answer(
        self, url: str, method: str, follow: bool, limit: int | None = None
    ) -> tuple[dict[str, str], bytes]:
        """The headers, by lowercase name, and body of the answer at `url`.

        Args:
            url: What to ask.
            method: HEAD or GET.
            follow: Whether to follow redirects; the first answer for a file carries its pin.
            limit: The most of the body to read, if not all of it.

        Returns:
            The headers and the body.
        """
        request = urllib.request.Request(url, method=method)
        opener = self.redirected if follow else self.unredirected
        for wait in (1, 2, 4, 8, 16, 0):
            try:
                with opener.open(request, timeout=60) as answer:
                    return {
                        k.lower(): v for k, v in answer.headers.items()
                    }, answer.read(limit)
            except urllib.error.HTTPError as error:
                if 300 <= error.code < 400:
                    return {k.lower(): v for k, v in error.headers.items()}, b""
                if error.code not in RETRIED or not wait:
                    raise
            except urllib.error.URLError:
                if not wait:
                    raise
            time.sleep(wait)
        raise AssertionError("the last try raises")

    def check(self, pin: Pin) -> str | None:
        """Why the pin doesn't match Hugging Face at its commit, if it doesn't.

        Args:
            pin: The pin.

        Returns:
            The reason, or `None`.
        """
        if pin.revision is None:
            return f"{pin}: the record names no commit for {pin.repo}"
        url = FILE.format(
            repo=pin.repo, revision=pin.revision, path=urllib.parse.quote(pin.path)
        )
        for _ in range(3):
            headers, _ = self.answer(url, "HEAD", follow=False)
            location = headers.get("location", "")
            # A renamed repository sends its old name's requests to its new name, at the same commit.
            if "x-repo-commit" in headers or not location.startswith("/"):
                break
            url = urllib.parse.urljoin(url, location)
        return pin.refusal(
            headers, lambda: self.answer(url, "GET", True, MAX_READ + 1)[1]
        )

    def commit(self, repo: str, revision: str) -> str:
        """A commit's title, authors, and date, for the reviewer.

        Args:
            repo: The repository.
            revision: The commit.

        Returns:
            The commit, as one line.
        """
        url = COMMITS.format(repo=repo, revision=revision)
        latest = json.loads(self.answer(url, "GET", follow=True)[1])[0]
        authors = ", ".join(a["user"] for a in latest.get("authors", [])) or "no one"
        return f"{latest['title']!r} by {authors}, {latest['date']}"


class Unredirected(urllib.request.HTTPRedirectHandler):
    """Keeps a redirect as the answer, as an HTTPError."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--base",
        help="a commit to compare with: check only the pins added or changed since, and refuse an unlisted reupload",
    )
    args = parser.parse_args()
    head = pins(json.loads((ROOT / RECORD).read_text()))
    if args.base:
        # A base from before the record has no pins.
        shown = subprocess.run(
            ["git", "-C", str(ROOT), "show", f"{args.base}:{RECORD}"],
            check=False,
            capture_output=True,
            text=True,
        )
        base = pins(json.loads(shown.stdout)) if shown.returncode == 0 else {}
        changed = changes(base, head)
    else:
        changed = [(None, pin) for pin in head.values()]
    print(f"Checking {len(changed)} of the record's {len(head)} pins.")
    hugging_face = HuggingFace()
    refusals = [r for _, pin in changed if (r := hugging_face.check(pin))]
    if args.base:
        summary = []
        for old, new in changed:
            was = (
                f"{old.sha256} at {old.revision or 'an unrecorded commit'}"
                if old
                else "new"
            )
            line = (
                f"{new}: {was}, now {new.sha256} at {new.revision}, "
                f"{hugging_face.commit(new.repo, new.revision)}: "
                f"https://huggingface.co/{new.repo}/commit/{new.revision}"
            )
            print(line)
            summary.append(f"- {line}")
        allowed = ALLOWED.read_text() if ALLOWED.exists() else ""
        for old, new in reuploads(changed, allowed):
            refusals.append(
                f"{new}: a new SHA-256, {new.sha256}, for a file pinned at {old.sha256}. "
                f"A maintainer allows a reupload under the same name with a line in {ALLOWED.relative_to(ROOT)}: "
                f"{new} {new.sha256} <why>"
            )
        if summary and "GITHUB_STEP_SUMMARY" in os.environ:
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
                out.write("### Changed catalog pins\n\n" + "\n".join(summary) + "\n")
    for refusal in refusals:
        print(f"::error::{refusal}")
    if refusals:
        sys.exit(1)
    print(f"Each of the {len(changed)} pins matches Hugging Face at its commit.")


if __name__ == "__main__":
    main()
