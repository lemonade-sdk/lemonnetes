"""The docs' PowerShell blocks, for the Windows jobs that run them in Windows PowerShell 5.1.

check fails unless every PowerShell block in the repository's Markdown is in a section COVERED lists,
with the count it lists, and each listed section is extracted where CI runs it. blocks writes a
section's PowerShell blocks, and block one bash block the docs say runs in either shell, as scripts
to dot-source. wrap writes a job's own lines, which dot-source them, after a prelude. Each line of
each fails the script when its program fails, since Windows PowerShell runs on after a failed program.
"""

import argparse
import pathlib
import re
import subprocess
import sys

LANGUAGES = {"powershell", "pwsh", "ps1", "ps"}

# Each section with PowerShell blocks, and how many it has. Every section here must be extracted in
# check.yml or a script it runs.
COVERED = {
    ("README.md", "## Try it"): 2,
    # In the nightly run only.
    (".github/CONTRIBUTING.md", "## Run it from a clone"): 1,
    ("docs/playbooks/lemonade-on-kubernetes.md", "## Give each person a key"): 1,
    ("docs/playbooks/lemonade-on-kubernetes.md", "## Run it without the gateway"): 1,
    ("docs/playbooks/shared-tools.md", "## Turn tools on"): 1,
    ("docs/playbooks/connect-apps.md", "## Open WebUI"): 1,
    ("docs/playbooks/dashboards.md", "## Install Prometheus and Perses"): 1,
}

RUNNERS = [".github/workflows/check.yml", ".github/scripts/dashboards.sh"]

PRELUDE = r"""$ErrorActionPreference = 'Stop'
trap {
  $at = if ($_.InvocationInfo -and $_.InvocationInfo.Line) { "Line $($_.InvocationInfo.ScriptLineNumber), $($_.InvocationInfo.Line.Trim())," } else { 'The script' }
  $message = "$at failed: $($_.Exception.Message)" -replace 'l8s[-_][0-9a-f]{16,}', '<redacted>' -replace '([Bb]earer)\s+\S+', '$1 <redacted>' -replace '%', '%25' -replace "`r", '%0D' -replace "`n", '%0A'
  Write-Output "::error title=Docs step failed::$message"
  exit 1
}
$env:Path = "$env:SystemRoot\System32;$env:Path"
$curl = (Get-Command curl.exe).Source
Write-Output "PowerShell $($PSVersionTable.PSVersion), $curl"
if ($PSVersionTable.PSVersion.Major -ne 5 -or $curl -ne "$env:SystemRoot\System32\curl.exe") { throw "Not Windows PowerShell 5.1 with Windows' own curl" }
"""


def fences(path):
    """Yields each fenced code block in a Markdown file.

    Args:
        path: The file, relative to the repository's root.

    Yields:
        The block's language, its section's `## ` heading, its first line's number, and its lines, without the
        fence's indent.
    """
    heading = None
    fence = None
    for number, line in enumerate(
        pathlib.Path(path).read_text(encoding="utf-8").splitlines(), 1
    ):
        line = line.rstrip("\r")
        if fence is None:
            opened = re.fullmatch(r"( *)(```+)\s*([\w-]*)\s*", line)
            if opened:
                fence = (opened[1], opened[2], opened[3].lower(), number + 1, [])
            elif line.startswith("## "):
                heading = line
        elif line.strip() == fence[1] and line.startswith(fence[0]):
            yield fence[2], heading, fence[3], fence[4]
            fence = None
        else:
            fence[4].append(line.removeprefix(fence[0]))


def found():
    """Finds every PowerShell block in the repository's Markdown.

    Returns:
        Each section's blocks, as `file:line` locations, by file and heading.
    """
    sections = {}
    paths = subprocess.run(
        ["git", "ls-files", "*.md"], capture_output=True, text=True, check=True
    ).stdout.split()
    for path in paths:
        for language, heading, number, _ in fences(path):
            if language in LANGUAGES:
                sections.setdefault((path, heading), []).append(f"{path}:{number}")
    return sections


def checked(lines, path, first):
    """Adds a check after each complete statement that fails on a program's exit code.

    Args:
        lines: The block's lines.
        path: The block's file, for the failure.
        first: The number of the block's first line in it.

    Returns:
        The script.
    """
    out = []
    depth = 0
    for number, line in enumerate(lines, first):
        out.append(line)
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        depth += sum(line.count(c) for c in "({") - sum(line.count(c) for c in ")}")
        if depth == 0 and not line.rstrip().endswith(("|", "`")):
            text = line.strip().replace("'", "''")
            out.append(
                f"if ($LASTEXITCODE) {{ throw ('{path}:{number} exited with ' + $LASTEXITCODE + ': {text}') }}"
            )
    return "\n".join(out) + "\n"


def edit(lines, drop, replace):
    """Drops and replaces lines.

    Args:
        lines: The block's lines.
        drop: Lines to remove, each matched whole.
        replace: Pairs of text and its replacement.

    Returns:
        The edited lines, and the drops and replacements that matched.
    """
    kept = [line for line in lines if line not in drop]
    dropped = {line for line in drop if line in lines}
    replaced = set()
    for old, new in replace:
        if any(old in line for line in kept):
            replaced.add(old)
            kept = [line.replace(old, new) for line in kept]
    return kept, dropped, replaced


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("check", help="Fail unless every PowerShell block is covered")
    blocks = commands.add_parser(
        "blocks", help="Write a section's PowerShell blocks as 1.ps1, 2.ps1, and so on"
    )
    block = commands.add_parser(
        "block", help="Write the one block of a section that holds some text"
    )
    for command in (blocks, block):
        command.add_argument("file")
        command.add_argument("heading")
        command.add_argument("out", type=pathlib.Path)
        command.add_argument(
            "--drop", action="append", default=[], help="A line to leave out"
        )
        command.add_argument(
            "--replace", nargs=2, action="append", default=[], metavar=("OLD", "NEW")
        )
    block.add_argument("--containing", required=True)
    wrap = commands.add_parser(
        "wrap", help="Write standard input after the prelude, as a script to run"
    )
    wrap.add_argument("out", type=pathlib.Path)
    args = parser.parse_args()

    if args.command == "wrap":
        lines = sys.stdin.read().splitlines()
        args.out.write_text(
            PRELUDE + checked(lines, args.out.name, 1), encoding="utf-8-sig"
        )
        return

    if args.command == "check":
        sections = found()
        runners = "".join(
            pathlib.Path(runner).read_text(encoding="utf-8") for runner in RUNNERS
        )
        failed = False
        for (path, heading), locations in sorted(
            sections.items(), key=lambda item: item[1][0]
        ):
            expected = COVERED.get((path, heading))
            if expected != len(locations):
                failed = True
                print(
                    f"::error file={path},line={locations[0].rsplit(':', 1)[1]}::{path}'s {heading} has "
                    f"{len(locations)} PowerShell blocks, at {', '.join(locations)}, and COVERED in "
                    f"powershell-blocks.py lists {expected or 'none'}: run them in a Windows job, and list them"
                )
        for path, heading in COVERED:
            if (path, heading) not in sections:
                failed = True
                print(
                    f"::error::COVERED lists {path}'s {heading}, which has no PowerShell blocks now"
                )
            if f'powershell-blocks.py blocks {path} "{heading}"' not in runners:
                failed = True
                print(
                    f"::error::No Windows job extracts {path}'s {heading} with powershell-blocks.py blocks"
                )
        if failed:
            sys.exit(1)
        print(
            f"{sum(map(len, sections.values()))} PowerShell blocks, in {len(sections)} sections, each run on Windows"
        )
        return

    chosen = []
    for language, heading, number, lines in fences(args.file):
        if heading != args.heading:
            continue
        if args.command == "blocks" and language in LANGUAGES:
            chosen.append((number, lines))
        if args.command == "block" and any(args.containing in line for line in lines):
            chosen.append((number, lines))
    if args.command == "blocks" and len(chosen) != COVERED.get(
        (args.file, args.heading)
    ):
        sys.exit(
            f"{args.file}'s {args.heading} has {len(chosen)} PowerShell blocks; COVERED lists another count"
        )
    if args.command == "block" and len(chosen) != 1:
        sys.exit(
            f"{len(chosen)} blocks in {args.file}'s {args.heading} hold {args.containing!r}, not one"
        )
    dropped, replaced = set(), set()
    if args.command == "blocks":
        args.out.mkdir(parents=True, exist_ok=True)
    for index, (number, lines) in enumerate(chosen, 1):
        lines, drops, replacements = edit(lines, args.drop, args.replace)
        dropped |= drops
        replaced |= replacements
        out = args.out / f"{index}.ps1" if args.command == "blocks" else args.out
        # Windows PowerShell reads a script without a byte order mark in the system's code page.
        out.write_text(checked(lines, args.file, number), encoding="utf-8-sig")
        print(f"{out}: {args.file}:{number}")
    missing = [line for line in args.drop if line not in dropped] + [
        old for old, _ in args.replace if old not in replaced
    ]
    if missing:
        sys.exit(
            f"{args.file}'s {args.heading} no longer holds {missing}; update the job with it"
        )


if __name__ == "__main__":
    main()
