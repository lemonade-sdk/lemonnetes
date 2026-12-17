"""Checks a release's version, and finds the latest release, by SemVer's precedence.

A release is 0.MINOR.PATCH-alpha.N, with N from 1, while Lemonnetes is an alpha, or 0.MINOR.PATCH after it;
v0.1.0-alpha, released before the numbering, is one too. So 0.1.0-alpha < 0.1.0-alpha.1 < 0.1.0-alpha.2 <
0.1.0-alpha.10 < 0.1.0.
"""

import argparse
import re
import sys

SHAPE = re.compile(r"0\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-alpha(\.[1-9][0-9]*)?)?")


def precedence(version: str) -> tuple | None:
    """The key that orders versions as SemVer does, or None for a version that isn't a release's.

    Args:
        version: A version, such as `0.1.0-alpha.2`, without the tag's `v`.

    Returns:
        The numbers of the version's core, then whether it's a pre-release, which comes first, then its
        pre-release identifiers, a number before a word and each in its own order.
    """
    if not SHAPE.fullmatch(version):
        return None
    core, _, pre = version.partition("-")
    numbers = tuple(int(n) for n in core.split("."))
    if not pre:
        return (numbers, 1, ())
    return (
        numbers,
        0,
        tuple((0, int(i), "") if i.isdigit() else (1, 0, i) for i in pre.split(".")),
    )


def fail(message: str):
    """Prints `message` as a GitHub Actions annotation, on standard output where the runner reads it, and exits 1."""
    print(message)
    sys.exit(1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    check = commands.add_parser("check", help="Fail unless the version is a release's")
    check.add_argument("version")
    commands.add_parser(
        "latest",
        help="Print the latest release among git ls-remote's tags on standard input",
    )
    at_least = commands.add_parser(
        "at-least", help="Fail if the version comes before the latest release"
    )
    at_least.add_argument("version")
    at_least.add_argument("latest")
    args = parser.parse_args()

    if args.command == "check" and precedence(args.version) is None:
        fail(
            f"::error::{args.version} isn't 0.MINOR.PATCH-alpha.N, with N from 1, or 0.MINOR.PATCH"
        )
    if args.command == "latest":
        tags = [line.rsplit("refs/tags/v", 1)[-1].strip() for line in sys.stdin]
        released = [tag for tag in tags if precedence(tag) is not None]
        if released:
            print(max(released, key=precedence))
    if args.command == "at-least":
        version, latest = precedence(args.version), precedence(args.latest)
        if version is None or latest is None:
            fail(f"::error::{args.version} and {args.latest} must both be releases")
        if version < latest:
            fail(
                f"::error::{args.version} comes before the latest release, {args.latest}"
            )


if __name__ == "__main__":
    main()
