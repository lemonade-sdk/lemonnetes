#!/usr/bin/env bash
# Installs Lemonnetes on this Mac from this clone, start to finish: Xcode's command line tools, Homebrew, Rust, l8s built
# from the clone, Rancher Desktop with enough memory, then l8s install, a key for you, and a first chat. Runs on macOS's
# own bash 3.2.
#
#   bash .github/scripts/install-mac.sh                 # the default model
#   bash .github/scripts/install-mac.sh --model NAME    # another llamacpp model from l8s models catalog
#   bash .github/scripts/install-mac.sh --dry-run       # every step up to Rancher Desktop's start, then l8s's plan
#   bash .github/scripts/install-mac.sh --trust-ca FILE # CAs in PEM for the download to trust, if l8s finds none
#
# Safe to run again: each step skips what's done. Everything it prints also goes to mac-report/install.log at the
# clone's root, which holds no key. l8s installs this clone's chart with the images its release pins, which
# released-images.sh names; where Chart.yaml names another version, the released chart at Chart.yaml's version. On a
# network that re-signs HTTPS, l8s passes the download the CAs added to the Mac's System and login keychains.

set -euo pipefail

here=$(cd "$(dirname "$0")/../.." && pwd)
model=""
trust_ca=""
dry_run=0
while [ $# -gt 0 ]; do
  case $1 in
    --model) model=${2:?--model takes a name}; shift 2 ;;
    --trust-ca) trust_ca=${2:?--trust-ca takes a file}; shift 2 ;;
    --dry-run) dry_run=1; shift ;;
    -h|--help) sed -n '2,14p' "$0"; exit 0 ;;
    *) echo "unknown flag: $1" >&2; exit 2 ;;
  esac
done
if [ -n "$trust_ca" ] && [ "$trust_ca" != none ] && [ ! -r "$trust_ca" ]; then
  echo "--trust-ca: no file to read at $trust_ca" >&2
  exit 2
fi

mkdir -p "$here/mac-report"
log="$here/mac-report/install.log"
exec > >(tee "$log") 2>&1

step() { printf '\n==> %s\n' "$*"; }
die() {
  printf '\nFAILED: %s\nThe log is mac-report/install.log; fix the step, and run this again.\n' "$*"
  exit 1
}
trap 'die "line $LINENO: $BASH_COMMAND"' ERR

step "This Mac"
[ "$(uname -s)" = Darwin ] || die "this script is for macOS"
os=$(sw_vers -productVersion)
ram_gb=$(($(sysctl -n hw.memsize) / 1073741824))
echo "macOS $os, $(uname -m), ${ram_gb} GB of memory"
[ "${os%%.*}" -ge 13 ] || die "Rancher Desktop needs macOS 13 or later"
if [ "$ram_gb" -lt 16 ]; then
  echo "warning: under 16 GB, the default model may not fit; try --model Qwen3-0.6B-GGUF"
fi

step "Xcode's command line tools"
if ! xcode-select -p >/dev/null 2>&1; then
  xcode-select --install || true
  die "finish installing the command line tools in the window that opened, then run this again"
fi
echo "ok: $(xcode-select -p)"

step "Homebrew"
brew_env() {
  local b
  for b in /opt/homebrew/bin/brew /usr/local/bin/brew; do
    if [ -x "$b" ]; then
      eval "$("$b" shellenv)"
      return
    fi
  done
}
brew_env
if ! command -v brew >/dev/null; then
  /bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
  brew_env
fi
brew --version | head -n 1
# On Apple silicon, a new terminal finds Homebrew's bin, and l8s in it, only once zsh's profile says where, as
# Homebrew's installer asks you to do.
if [ "$(brew --prefix)" = /opt/homebrew ] && ! grep -qs 'brew shellenv' "$HOME/.zprofile" "$HOME/.zshrc"; then
  # shellcheck disable=SC2016 # zsh's own $(...), at login.
  echo 'eval "$(/opt/homebrew/bin/brew shellenv)"' >>"$HOME/.zprofile"
  echo "Added Homebrew to ~/.zprofile, for new terminals"
fi

step "Rust"
export PATH="$HOME/.cargo/bin:$PATH"
if ! command -v rustup >/dev/null; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain none
fi
# rust-toolchain.toml in crates/ pins the toolchain.
(cd "$here/crates" && rustup toolchain install && cargo --version)

step "l8s, built from this clone (a few minutes the first time)"
# Built as a release is, at the clone's version, which picks the images below.
version=$(sed -n 's/^version: //p' "$here/deploy/chart/lemonnetes/Chart.yaml")
[ -n "$version" ] || die "deploy/chart/lemonnetes/Chart.yaml names no version"
(cd "$here/crates" && L8S_VERSION=$version cargo build --release -p cli --locked)
if brew list --formula l8s >/dev/null 2>&1; then
  echo "Replacing Homebrew's l8s, which can't install on a Mac yet"
  brew uninstall l8s
fi
bin="$(brew --prefix)/bin"
l8s="$bin/l8s"
if [ -w "$bin" ]; then
  install -m 0755 "$here/crates/target/release/l8s" "$l8s"
else
  sudo install -m 0755 "$here/crates/target/release/l8s" "$l8s"
fi
hash -r
echo "$l8s: $("$l8s" --version)"
if [ "$(command -v l8s)" != "$l8s" ]; then
  echo "warning: $(command -v l8s || echo 'no l8s') comes first on PATH, not $l8s; remove it, or put $bin first"
fi

step "The chart, and its images"
# This clone's chart, with what it adds since its release, such as the trustedCAs a network that re-signs HTTPS needs,
# runs its release's images, which l8s otherwise has a released chart pin; config.json then names the chart, for later
# l8s commands. A chart at a version not yet released here would need images built from the clone, so then l8s
# installs the released chart at that version, named outright, over any chart config.json names.
# shellcheck source=released-images.sh
. "$here/.github/scripts/released-images.sh"
if [ "$released_version" = "$version" ]; then
  install_args=(--chart "$here/deploy/chart/lemonnetes" --gateway-image "$released_gateway"
    --lemonade-image "$released_lemonade")
  echo "This clone's chart, $version, with its release's images:"
  echo "  $released_gateway"
  echo "  $released_lemonade"
else
  install_args=(--chart oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version "$version")
  echo "warning: released-images.sh names $released_version's images, not $version's, so l8s installs the released" \
    "chart at $version, from ghcr.io, which may lack this clone's chart changes"
fi
if [ -n "$model" ]; then
  install_args+=(--model "$model")
fi
if [ -n "$trust_ca" ]; then
  install_args+=(--trust-ca "$trust_ca")
fi
# The CAs l8s passes the download Job, from l8s install's plan, which names how many but not the certificates.
trusted_cas() {
  local cas
  # awk reads to the end, so printf never meets a closed pipe.
  cas=$(printf '%s\n' "$1" | awk '!found && (i = index($0, "{\"trustedCAs\":")) { print substr($0, i); found = 1 }')
  if [ -n "$cas" ]; then
    echo "Trusted CAs: $cas"
  else
    echo "Trusted CAs: none besides the public ones, as l8s found none added to this Mac's keychains; if the download" \
      "fails with curl's error 60, on a network that re-signs HTTPS, run this again with --trust-ca FILE, its root" \
      "certificate in PEM"
  fi
}

step "Rancher Desktop"
app="/Applications/Rancher Desktop.app"
if [ ! -d "$app" ]; then
  brew install --cask rancher
fi
# ~/.rd/bin, where a new terminal finds rdctl, appears only once Rancher Desktop first starts; before, it's in the app.
export PATH="$HOME/.rd/bin:$PATH:$app/Contents/Resources/resources/darwin/bin"
rdctl=$(command -v rdctl) || die "Rancher Desktop is installed, but rdctl is in neither ~/.rd/bin nor $app"
echo "rdctl: $rdctl"
"$rdctl" version

rd="$here/crates/cli/src/host/rancher_desktop.rs"
k8s=$(sed -n 's/^pub const RANCHER_DESKTOP_KUBERNETES: &str = "\(.*\)";$/\1/p' "$rd")
engine=$(sed -n 's/^pub const RANCHER_DESKTOP_ENGINE: &str = "\(.*\)";$/\1/p' "$rd")
[ -n "$k8s" ] && [ -n "$engine" ] || die "$rd no longer pins Rancher Desktop's Kubernetes and engine as this reads them"
# l8s install asks the virtual machine for 6,704 MiB: 10 GB leaves room, half of a larger Mac's more, and the Mac keeps
# 4 GB. l8s install gives a first start the same, as vm_memory_gb in rancher_desktop.rs says.
want=10
if [ "$ram_gb" -ge 24 ]; then
  want=$((ram_gb / 2))
fi
if [ "$want" -gt $((ram_gb - 4)) ]; then
  want=$((ram_gb - 4))
fi
settings="$HOME/Library/Preferences/rancher-desktop/settings.json"
memory() { "$rdctl" list-settings | plutil -extract virtualMachine.memoryInGB raw -o - - 2>/dev/null || echo 0; }
me=$(id -un | tr '[:upper:]' '[:lower:]' | tr -cd 'a-z0-9-')

if [ "$dry_run" = 1 ]; then
  step "Rancher Desktop, next (the dry run stops before its virtual machine starts)"
  if "$rdctl" list-settings >/dev/null 2>&1; then
    echo "It runs, so: rdctl start --no-modal-dialogs --virtual-machine.memory-in-gb=$want --wait," \
      "if it has under $want GB (it has $(memory))"
  elif [ -f "$settings" ]; then
    echo "Would run: rdctl start --no-modal-dialogs --virtual-machine.memory-in-gb=$want --wait" \
      "(or more, if it has more), keeping its other settings, which l8s install checks"
  else
    echo "First start: l8s install's plan, below, starts it, with Kubernetes $k8s on $engine, ${want} GB," \
      "at login, in the background"
  fi
  step "l8s install's plan"
  status=0
  plan=$("$l8s" --dry-run install "${install_args[@]}" 2>&1) || status=$?
  printf '%s\n' "$plan"
  [ "$status" = 0 ] || die "l8s --dry-run install exited $status"
  trusted_cas "$plan"
  trap - ERR
  cat <<EOF

The dry run stops here. Without --dry-run, it starts Rancher Desktop as above, then runs:
  l8s install ${install_args[*]}
  l8s status
  l8s user add $me
  l8s key create --user $me
  l8s chat --user $me "Say hello in five words"
Log: mac-report/install.log
EOF
  exit 0
fi

step "Rancher Desktop's virtual machine"
# rdctl start applies the settings it's given, whether Rancher Desktop runs or not, and --wait waits
# for Kubernetes; rdctl set has no --wait. It never lowers memory a user gave it. l8s install never
# resizes a virtual machine that has settings, so this script, which you ran to set it up, does.
if "$rdctl" list-settings >/dev/null 2>&1; then
  have=$(memory)
  if [ "$have" -lt "$want" ]; then
    echo "Giving Rancher Desktop's virtual machine ${want} GB (it has ${have}); this restarts it"
    "$rdctl" start --no-modal-dialogs --virtual-machine.memory-in-gb="$want" --wait
  fi
  echo "Virtual machine memory: $(memory) GB"
elif [ -f "$settings" ]; then
  have=$(plutil -extract virtualMachine.memoryInGB raw -o - "$settings" 2>/dev/null || echo 0)
  if [ "$have" -gt "$want" ]; then
    want=$have
  fi
  echo "Starting Rancher Desktop with its own settings, which l8s install checks, and ${want} GB"
  "$rdctl" start --no-modal-dialogs --virtual-machine.memory-in-gb="$want" --wait
  echo "Virtual machine memory: $(memory) GB"
else
  # l8s install finds rdctl in the app, and gives a first start Kubernetes $k8s on $engine, the same memory, and a
  # start at login, in the background.
  echo "First start: l8s install starts it, with Kubernetes $k8s on $engine and ${want} GB (a few minutes)"
fi

step "l8s install (the model's download can sit quiet for several minutes)"
trusted_cas "$("$l8s" --dry-run install "${install_args[@]}" 2>&1 || true)"
"$l8s" install "${install_args[@]}"

step "l8s status"
"$l8s" status

step "A key for you, and a first chat"
"$l8s" user add "$me" || echo "($me is there already)"
"$l8s" key create --user "$me"
"$l8s" chat --user "$me" "Say hello in five words"

trap - ERR
cat <<EOF

Lemonnetes runs on this Mac.
  Chat:          l8s chat --user $me "your question"
  Connect apps:  eval "\$(l8s env --user $me)", which sets OPENAI_BASE_URL and OPENAI_API_KEY
  Watch it:      l8s watch
  More models:   l8s models catalog, then l8s models add NAME; on Apple silicon, llamacpp ones
  Remove it:     l8s uninstall
Log: mac-report/install.log
EOF
