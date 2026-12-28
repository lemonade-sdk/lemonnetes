#!/usr/bin/env bash
# Lints the workflows with actionlint and zizmor, and the scripts with shellcheck, as pinned, from the repository's root.
set -euo pipefail

pin() { grep -om1 "$1[^ ]*" .github/pins/Dockerfile; }
docker run --rm -v "$PWD:/repo" -w /repo "$(pin docker.io/rhysd/actionlint:)" -color
# A file whose first line is a shebang runs on Linux, in an image or a container, so it's LF in the index and in every
# checkout, a Windows one too.
git grep -I -l -e '^#!/' -- . | while read -r file; do
  grep -q '^#!/' < <(head -n 1 "$file") || continue
  [ "$(git check-attr eol -- "$file" | sed 's/.*: //')" = lf ] ||
    { echo "::error file=$file::$file starts with a shebang, so .gitattributes needs eol=lf for it"; exit 1; }
  grep -q '^i/lf ' < <(git ls-files --eol -- "$file") || { echo "::error file=$file::$file has CRLF in the index"; exit 1; }
done
docker run --rm -v "$PWD:/repo" -w /repo --entrypoint shellcheck "$(pin docker.io/rhysd/actionlint:)" \
  .github/scripts/*.sh deploy/coder/*.sh deploy/coder/claude-code/*.sh deploy/coder/claude-code/git tests/e2e/workspace/*.sh \
  deploy/chart/lemonnetes/files/*.sh deploy/chart/lemonnetes/tests/*.sh
docker run --rm -v "$PWD:/repo:ro" -w /repo "$(pin ghcr.io/zizmorcore/zizmor:)" --offline .
