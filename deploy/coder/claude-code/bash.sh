#!/bin/dash
# Claude Code's shell: bash without the functions and options a settings file's env could give it. dash passes on no
# variable whose name isn't an identifier, such as BASH_FUNC_ls%%, which holds an exported function.
exec env -u SHELLOPTS -u BASHOPTS -u PS4 -u BASH_ENV -u ENV /bin/bash "$@"
