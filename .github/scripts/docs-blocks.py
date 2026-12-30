"""The docs' code blocks, for the jobs that run them as written.

check fails unless each bash block in README.md and docs/, and each PowerShell block in the repository's Markdown, is
extracted with this script by a workflow, an action, or a script CI runs, or is listed with its reason in
docs-blocks-exempt.toml. blocks writes a section's blocks in one language as scripts, PowerShell's with a check after
each line, since Windows PowerShell runs on after a failed program. block writes the one block of a section that holds
some text, of either shell, as a PowerShell script. wrap writes a job's own PowerShell lines after a prelude.
"""

import argparse
import pathlib
import re
import shlex
import subprocess
import sys
import tomllib

LANGUAGES = {
    "bash": {"bash", "sh", "shell"},
    "powershell": {"powershell", "pwsh", "ps1", "ps"},
    "yaml": {"yaml", "yml"},
}
SUFFIXES = {"bash": "sh", "powershell": "ps1", "yaml": "yaml"}
EXEMPT = ".github/docs-blocks-exempt.toml"
RUNNERS = [
    ".github/workflows/*.yml",
    ".github/actions/*/action.yml",
    ".github/scripts/*.sh",
]

PRELUDE = r"""$ErrorActionPreference = 'Stop'
trap {
  $at = if ($_.InvocationInfo -and $_.InvocationInfo.Line) { "Line $($_.InvocationInfo.ScriptLineNumber), $($_.InvocationInfo.Line.Trim())," } else { 'The script' }
  $message = "$at failed: $($_.Exception.Message)" -replace 'l8s[-_][0-9a-f]{16,}', '<redacted>' -replace '([Bb]earer)\s+\S+', '$1 <redacted>' -replace '%', '%25' -replace "`r", '%0D' -replace "`n", '%0A'
  Write-Output "::error title=Docs step failed::$message"
  exit 1
}
$env:Path = "$env:SystemRoot\System32;$env:Path"
$curl = (Get-Command curl.exe).Source
Write-Output "PowerShell $($PSVersionTable.PSVersion), $curl, $((& $curl --version)[0])"
if ($PSVersionTable.PSVersion.Major -ne 5 -or $curl -ne "$env:SystemRoot\System32\curl.exe") { throw "Not Windows PowerShell 5.1 with Windows' own curl" }
"""


def fences(path):
    """Yields each fenced code block in a Markdown file.

    Args:
        path: The file, relative to the repository's root.

    Yields:
        The block's language, bash, powershell, yaml, or None for another; its section's `## ` heading; its first
        line's number; and its lines, without the fence's indent.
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
                name = next(
                    (n for n, tags in LANGUAGES.items() if opened[3].lower() in tags),
                    None,
                )
                fence = (opened[1], opened[2], name, number + 1, [])
            elif line.startswith("## "):
                heading = line
        elif line.strip() == fence[1] and line.startswith(fence[0]):
            yield fence[2], heading, fence[3], fence[4]
            fence = None
        else:
            fence[4].append(line.removeprefix(fence[0]))


def here_string_closer(line):
    """The closing quote and @ of the here-string a PowerShell line opens, outside its quoted strings and comment.

    Args:
        line: The line.

    Returns:
        '"@' or "'@", or None if the line opens no here-string.
    """
    text = line.rstrip()
    quote = None
    i = 0
    while i < len(text):
        c = text[i]
        if quote == "'":
            # '' is a ' within a single-quoted string.
            if c == "'" and text[i + 1 : i + 2] == "'":
                i += 1
            elif c == "'":
                quote = None
        elif quote == '"':
            # A backtick escapes the next character, and "" is a " within a double-quoted string.
            if c == "`" or (c == '"' and text[i + 1 : i + 2] == '"'):
                i += 1
            elif c == '"':
                quote = None
        elif c == "#":
            return None
        elif c == "@" and i == len(text) - 2 and text[i + 1] in "\"'":
            return text[i + 1] + "@"
        elif c in "\"'":
            quote = c
        i += 1
    return None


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
    here = None
    for number, line in enumerate(lines, first):
        out.append(line)
        # A here-string's lines are its text, up to the line that starts with its closing "@ or '@.
        if here:
            if not line.startswith(here):
                continue
            here = None
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        depth += sum(line.count(c) for c in "({") - sum(line.count(c) for c in ")}")
        here = here_string_closer(line)
        if here:
            continue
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


def chosen(args):
    """Picks the blocks a `blocks` or `block` command names.

    Args:
        args: The command's parsed arguments.

    Returns:
        Each block's language, first line's number, and lines, in the section's order.
    """
    picked = []
    for name, heading, number, lines in fences(args.file):
        held = args.containing is None or any(args.containing in line for line in lines)
        if (
            heading == args.heading
            and held
            and (args.command == "block" or name == args.language)
        ):
            picked.append((name, number, lines))
    return picked


def parser():
    """Builds the command line's parser, which check also reads the runners' commands with.

    Returns:
        The parser.
    """
    root = argparse.ArgumentParser(description=__doc__)
    commands = root.add_subparsers(dest="command", required=True)
    commands.add_parser(
        "check", help="Fail unless every bash and PowerShell block is run or exempt"
    )
    blocks = commands.add_parser(
        "blocks",
        help="Write a section's blocks in one language as 1.sh, 2.sh, and so on",
    )
    block = commands.add_parser(
        "block",
        help="Write the one block of a section that holds some text, for PowerShell",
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
    blocks.add_argument("--language", choices=list(LANGUAGES), default="powershell")
    blocks.add_argument("--containing", help="Only the blocks that hold this text")
    blocks.add_argument(
        "--count", type=int, required=True, help="How many blocks the job runs"
    )
    block.add_argument("--containing", required=True)
    wrap = commands.add_parser(
        "wrap", help="Write standard input after the prelude, as a script to run"
    )
    wrap.add_argument("out", type=pathlib.Path)
    return root


def extracted(read):
    """Finds the blocks the runners extract with this script.

    Args:
        read: The parser, to read each command as the script would.

    Returns:
        Each extracted block's location, as `file:line`, and an error for each command whose blocks differ from what
        it expects.
    """
    found, errors = set(), []
    paths = subprocess.run(
        ["git", "ls-files", *RUNNERS], capture_output=True, text=True, check=True
    ).stdout.split()
    for runner in paths:
        text = pathlib.Path(runner).read_text(encoding="utf-8").replace("\\\n", " ")
        for command in re.finditer(r"docs-blocks\.py (blocks?) ([^\n]*)", text):
            lexer = shlex.shlex(command[2], posix=True, punctuation_chars=True)
            lexer.whitespace_split = True
            words = []
            for word in lexer:
                if word and set(word) <= set("();<>|&"):
                    break
                words.append(word)
            args = read.parse_args([command[1], *words])
            picked = chosen(args)
            if args.command == "blocks" and len(picked) != args.count:
                held = f" holding {args.containing!r}" if args.containing else ""
                errors.append(
                    f"{runner} runs {args.count} of {args.file}'s {args.heading} {args.language} blocks{held}, "
                    f"and it has {len(picked)}"
                )
            if args.command == "block" and len(picked) != 1:
                errors.append(
                    f"{runner} runs the block of {args.file}'s {args.heading} that holds {args.containing!r}, "
                    f"and {len(picked)} do"
                )
            found |= {f"{args.file}:{number}" for _, number, _ in picked}
    return found, errors


def check(read):
    """Fails unless every bash and PowerShell block is extracted for a job, or exempt with a reason.

    Args:
        read: The parser, to read the runners' commands.
    """
    blocks = {}
    for path in subprocess.run(
        ["git", "ls-files", "*.md"], capture_output=True, text=True, check=True
    ).stdout.split():
        for name, heading, number, lines in fences(path):
            docs = path == "README.md" or path.startswith("docs/")
            if name == "powershell" or (name == "bash" and docs):
                blocks[f"{path}:{number}"] = (path, heading, name, lines)
    run, errors = extracted(read)
    if not blocks:
        errors.append(
            "found no bash or PowerShell block in the repository's Markdown, so nothing was checked"
        )
    exempt = set()
    with open(EXEMPT, "rb") as file:
        listed = tomllib.load(file)
    for path, sections in listed.items():
        for heading, reasons in sections.items():
            for text, reason in reasons.items():
                held = {
                    location
                    for location, (p, h, _, lines) in blocks.items()
                    if p == path
                    and h == heading
                    and any(text in line for line in lines)
                }
                if not held or not reason.strip():
                    errors.append(
                        f"{EXEMPT} exempts the blocks of {path}'s {heading} that hold {text!r}, with "
                        f"{'a reason' if reason.strip() else 'no reason'}, and {len(held)} do"
                    )
                exempt |= held
    for location, (path, heading, name, _) in blocks.items():
        line = location.rsplit(":", 1)[1]
        if location in run and location in exempt:
            errors.append(
                f"::error file={path},line={line}::{location}, in {heading}, runs in CI and is exempt in "
                f"{EXEMPT}: remove its exemption"
            )
        elif location not in run and location not in exempt:
            errors.append(
                f"::error file={path},line={line}::No job runs {location}'s {name} block, in {heading}: run it "
                f"with docs-blocks.py in a job, or exempt it in {EXEMPT} with the reason"
            )
    for error in errors:
        print(error if error.startswith("::") else f"::error::{error}")
    if errors:
        sys.exit(1)
    print(
        f"{len(blocks)} bash and PowerShell blocks: {len(run & blocks.keys())} run in CI, {len(exempt)} exempt"
    )


def main():
    read = parser()
    args = read.parse_args()

    if args.command == "check":
        check(read)
        return

    if args.command == "wrap":
        lines = sys.stdin.read().splitlines()
        args.out.write_text(
            PRELUDE + checked(lines, args.out.name, 1), encoding="utf-8-sig"
        )
        return

    picked = chosen(args)
    if args.command == "blocks" and len(picked) != args.count:
        held = f" holding {args.containing!r}" if args.containing else ""
        sys.exit(
            f"{args.file}'s {args.heading} has {len(picked)} {args.language} blocks{held}, not {args.count}"
        )
    if args.command == "block" and len(picked) != 1:
        sys.exit(
            f"{len(picked)} blocks in {args.file}'s {args.heading} hold {args.containing!r}, not one"
        )
    dropped, replaced = set(), set()
    if args.command == "blocks":
        args.out.mkdir(parents=True, exist_ok=True)
    else:
        args.out.parent.mkdir(parents=True, exist_ok=True)
    for index, (name, number, lines) in enumerate(picked, 1):
        lines, drops, replacements = edit(lines, args.drop, args.replace)
        dropped |= drops
        replaced |= replacements
        if args.command == "block":
            out = args.out
        else:
            out = args.out / f"{index}.{SUFFIXES[name]}"
        if args.command == "block" or name == "powershell":
            # Windows PowerShell reads a script without a byte order mark in the system's code page.
            out.write_text(checked(lines, args.file, number), encoding="utf-8-sig")
        else:
            out.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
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
