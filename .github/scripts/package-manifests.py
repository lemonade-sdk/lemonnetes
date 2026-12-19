"""Writes a release's Homebrew formula, Scoop manifest, and krew plugin manifest.

Each pins the release's files by the SHA-256 its SHA256SUMS lists, which this checks against the files
themselves. It writes Formula/l8s.rb, bucket/l8s.json, and plugins/l8s.yaml under --out, from the
templates in .github/packaging; the release opens a pull request with them in the repository's root.
"""

import argparse
import hashlib
import pathlib
import string

PACKAGING = pathlib.Path(__file__).resolve().parents[1] / "packaging"
MANIFESTS = {
    "homebrew.rb": "Formula/l8s.rb",
    "scoop.json": "bucket/l8s.json",
    "krew.yaml": "plugins/l8s.yaml",
}


def pins(release: pathlib.Path) -> dict[str, str]:
    """The SHA-256 of each CLI file and archive, named for the templates.

    Args:
        release: The directory holding the release's files and SHA256SUMS.

    Returns:
        Each file's SHA-256, by its name without `l8s-` or `.exe`, with `_` for `-` and `.`, such as
        `macos_arm64` or `linux_amd64_tar_gz`.

    Raises:
        SystemExit: If a file differs from the SHA-256 SHA256SUMS lists.
    """
    found = {}
    for line in (release / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
        listed, name = line.split(maxsplit=1)
        name = name.removeprefix("*")
        if not name.startswith("l8s-") or name.endswith((".deb", ".rpm")):
            continue
        actual = hashlib.sha256((release / name).read_bytes()).hexdigest()
        if actual != listed:
            raise SystemExit(
                f"{name} has SHA-256 {actual}, and SHA256SUMS lists {listed}"
            )
        key = name.removeprefix("l8s-").removesuffix(".exe")
        found[key.replace("-", "_").replace(".", "_")] = listed
    return found


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--release",
        type=pathlib.Path,
        required=True,
        help="The directory holding the release's files and SHA256SUMS",
    )
    parser.add_argument(
        "--version", required=True, help="The release's version, such as 0.2.0-alpha"
    )
    parser.add_argument(
        "--out",
        type=pathlib.Path,
        required=True,
        help="The directory to write the manifests under, such as the repository's root",
    )
    parser.add_argument(
        "--url",
        help="Where the files are served [default: the release's download URL on GitHub]",
    )
    args = parser.parse_args()
    url = (
        args.url
        or f"https://github.com/lemonade-sdk/lemonnetes/releases/download/v{args.version}"
    )
    values = {"version": args.version, "url": url, **pins(args.release)}
    for template, manifest in MANIFESTS.items():
        text = string.Template(
            (PACKAGING / template).read_text(encoding="utf-8")
        ).substitute(values)
        out = args.out / manifest
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(text, encoding="utf-8", newline="\n")
        print(out)


if __name__ == "__main__":
    main()
