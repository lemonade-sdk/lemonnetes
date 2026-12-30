#!/bin/dash
# Claude Code's shell: bash with only the variables Claude Code and the pod set, none a settings file's env adds, such
# as PYTHONPATH or SHELLOPTS. dash passes on no variable whose name isn't an identifier, such as BASH_FUNC_ls%%, which
# holds an exported function. CLAUDE_ENV_FILE then sets the image's own.
set -f
IFS='
'
set -- /bin/bash "$@"
for name in $(env | sed -n 's/^\([A-Za-z_][A-Za-z_0-9]*\)=.*/\1/p'); do
  case $name in
    PATH | HOME | SHELL | LANG | TERM | AI_AGENT | CLAUDECODE | CLAUDE_* | COREPACK_ENABLE_AUTO_PIN | GIT_EDITOR) ;;
    GIT_AUTHOR_NAME | GIT_AUTHOR_EMAIL | GIT_COMMITTER_NAME | GIT_COMMITTER_EMAIL) ;;
    *) set -- -u "$name" "$@" ;;
  esac
done
exec env "$@"
