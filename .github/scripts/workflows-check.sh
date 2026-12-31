#!/usr/bin/env bash
# Lints the workflows with actionlint and zizmor, and the scripts with shellcheck, as pinned, from the repository's root.
set -euo pipefail

pin() { grep -om1 "$1[^ ]*" .github/pins/Dockerfile; }
# In CI, each finding is an annotation on its line: actionlint's documented template, and zizmor's own format.
actionlint=(-color)
zizmor=()
if [ "${GITHUB_ACTIONS:-}" = true ]; then
  # shellcheck disable=SC2016 # actionlint's template, not the shell's.
  actionlint=(-format '{{range $err := .}}::error file={{$err.Filepath}},line={{$err.Line}},col={{$err.Column}},title=actionlint {{$err.Kind}}::{{$err.Message}}%0A```%0A{{replace $err.Snippet "\\n" "%0A"}}%0A```\n{{end}}')
  zizmor=(--format github)
fi
docker run --rm -v "$PWD:/repo" -w /repo "$(pin docker.io/rhysd/actionlint:)" "${actionlint[@]}"
# A file whose first line is a shebang runs on Linux, in an image or a container, so it's LF in the index and in every
# checkout, a Windows one too.
git grep -I -l -e '^#!/' -- . | while read -r file; do
  grep -q '^#!/' < <(head -n 1 "$file") || continue
  [ "$(git check-attr eol -- "$file" | sed 's/.*: //')" = lf ] ||
    { echo "::error file=$file::$file starts with a shebang, so .gitattributes needs eol=lf for it"; exit 1; }
  grep -q '^i/lf ' < <(git ls-files --eol -- "$file") || { echo "::error file=$file::$file has CRLF in the index"; exit 1; }
done
docker run --rm -v "$PWD:/repo" -w /repo --entrypoint shellcheck "$(pin docker.io/rhysd/actionlint:)" \
  .github/scripts/*.sh deploy/coder/*.sh deploy/coder/claude-code/*.sh deploy/coder/claude-code/git deploy/plasm/*.sh tests/e2e/workspace/*.sh \
  deploy/chart/lemonnetes/files/*.sh deploy/chart/lemonnetes/tests/*.sh
docker run --rm -v "$PWD:/repo:ro" -w /repo "$(pin ghcr.io/zizmorcore/zizmor:)" --offline "${zizmor[@]}" .
