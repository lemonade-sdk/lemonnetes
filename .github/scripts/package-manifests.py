"""Writes a release's Homebrew formula and Scoop manifest, and the images install-mac.sh installs.

Each manifest pins the release's files by the SHA-256 its SHA256SUMS lists, which this checks against the files
themselves. It writes Formula/l8s.rb and bucket/l8s.json under --out, from the
templates in .github/packaging; the release opens a pull request with them in the repository's root. Given the
images' digests, it writes .github/scripts/released-images.sh too, which names the gateway's and the slim Lemonade
images that install-mac.sh and mac-e2e.sh install this clone's chart with.
"""

import argparse
import hashlib
import pathlib
import re
import string

PACKAGING = pathlib.Path(__file__).resolve().parents[1] / "packaging"
MANIFESTS = {
    "homebrew.rb": "Formula/l8s.rb",
    "scoop.json": "bucket/l8s.json",
}
# Written only with --gateway-digest and --lemonade-digest.
IMAGES = {"released-images.sh": ".github/scripts/released-images.sh"}
DIGEST = re.compile(r"sha256:[0-9a-f]{64}")


def pins(release: pathlib.Path) -> dict[str, str]:
    """The SHA-256 of each CLI file, named for the templates.

    Args:
        release: The directory holding the release's files and SHA256SUMS.

    Returns:
        Each file's SHA-256, by its name without `l8s-` or `.exe`, with `_` for `-` and `.`, such as
        `macos_arm64` or `windows_amd64`.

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
            raise SystemExit(f"{name} has SHA-256 {actual}, and SHA256SUMS lists {listed}")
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
    parser.add_argument("--version", required=True, help="The release's version, such as 0.2.0-alpha")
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
    parser.add_argument("--gateway-digest", help="The gateway image's digest, sha256:..., which the chart pins")
    parser.add_argument("--lemonade-digest", help="The slim Lemonade image's digest, sha256:..., which the chart pins")
    args = parser.parse_args()
    url = args.url or f"https://github.com/lemonade-sdk/lemonnetes/releases/download/v{args.version}"
    values = {"version": args.version, "url": url, **pins(args.release)}
    manifests = dict(MANIFESTS)
    digests = (args.gateway_digest, args.lemonade_digest)
    if any(digests):
        for digest in digests:
            if digest is None or not DIGEST.fullmatch(digest):
                raise SystemExit(f"--gateway-digest and --lemonade-digest take sha256:<64 hex>, not {digest}")
        values |= {"gateway_digest": args.gateway_digest, "lemonade_digest": args.lemonade_digest}
        manifests |= IMAGES
    for template, manifest in manifests.items():
        text = string.Template((PACKAGING / template).read_text(encoding="utf-8")).substitute(values)
        out = args.out / manifest
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(text, encoding="utf-8", newline="\n")
        print(out)


if __name__ == "__main__":
    main()
