#!/usr/bin/env bash
# Run after cargo build. Keep all profiles and generated scripts in a fresh home.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
export EIRENE_INSTALL_DIR=${1:-"$root/target/debug"}
[[ -x "$EIRENE_INSTALL_DIR/eirene" ]]
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export HOME="$work/home" XDG_CONFIG_HOME="$work/user's config" SHELL=/bin/bash
export ZDOTDIR="$HOME" EIRENE_NO_PATH=0 EIRENE_NO_COMPLETIONS=0
unset EIRENE_POWERSHELL_SETUP
mkdir -p "$HOME"
printf '# user settings\n' >"$HOME/.bashrc"
setup() { bash "$root/install.sh" --configure-shells >/dev/null; }
EIRENE_NO_COMPLETIONS=1 setup
[[ ! -e "$XDG_CONFIG_HOME/eirene/completions/eirene.bash" ]]
setup
echo stale >"$XDG_CONFIG_HOME/eirene/completions/eirene.bash"
setup
grep -qx '# user settings' "$HOME/.bashrc"
[[ $(grep -c 'eirene.bash' "$HOME/.bashrc") == 1 ]]
sh -eu -c '. "$HOME/.profile"'
login="$HOME/.profile"
if [[ -f "$HOME/.bash_profile" ]]; then login="$HOME/.bash_profile"; fi
for profile in "$HOME/.bashrc" "$login"; do
  bash --noprofile --norc -ic '
    source "$1"
    complete -p eirene || exit 1
    COMP_WORDS=(eirene --resu)
    COMP_CWORD=1
    _eirene_complete
    [[ ${COMPREPLY[*]} == --resume ]]
  ' bash "$profile" </dev/null
done
