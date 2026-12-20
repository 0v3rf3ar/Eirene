#!/usr/bin/env bash
# Exercise the installer with fake OS files and no host package managers in PATH.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
mkdir bin lib
ln -s "$(command -v uname)" bin/uname
ln -s "$(command -v grep)" bin/grep
sed -e 's|release=/etc/os-release|release=./os-release|' \
    -e 's|for dir in /usr/lib .*; do|for dir in ./lib; do|' \
    -e 's|! -s /etc/|! -s ./etc/|g' -e 's|/var/lib/apt/lists|./lists|' \
    "$root/install.sh" >installer
cat >bin/manager <<'MOCK'
#!/bin/bash
case "${0##*/}" in
  sudo) exec "$@" ;;
  apt-cache) echo 'Package: libssl3t64'; exit ;;
  pacman) if [[ $1 == -Si ]]; then exit 0; fi ;;
esac
echo "${0##*/} $*" >>calls
[[ $1 != update ]] || exit 0
[[ ! -e fail ]] || exit 1
[[ ! -e broken ]] || exit 0
for file in libgcc_s.so.1 libstdc++.so.6 libssl.so.3 libcrypto.so.3; do : >"lib/$file"; done
echo cert >etc/ssl/cert.pem
/bin/ln -sf manager bin/bwrap
/bin/ln -sf manager bin/xdg-open
MOCK
chmod +x bin/manager
for name in sudo apk apt-get apt-cache pacman dnf zypper xbps-install; do ln -s manager "bin/$name"; done
run_check() { PATH="$work/bin" /bin/bash installer --install-dependencies; }
check() {
  rm -rf lib etc bin/bwrap bin/xdg-open calls
  mkdir -p lib etc/ssl
  printf 'ID=%s\nID_LIKE="%s"\n' "$1" "${3:-}" >os-release
  run_check >/dev/null
  grep -Fx "$2 ca-certificates bubblewrap xdg-utils" calls
  : >calls
  run_check >/dev/null
  [[ ! -s calls ]]
}
check alpine 'apk add --no-cache libgcc libstdc++ libssl3 libcrypto3'
check mint 'apt-get install -y --no-install-recommends libgcc-s1 libstdc++6 libssl3t64' 'ubuntu debian'
check fedora 'dnf install -y libgcc libstdc++ openssl-libs'
check arch 'pacman -S --needed --noconfirm libgcc libstdc++ openssl-3'
check opensuse-leap 'zypper --non-interactive install libgcc_s1 libstdc++6 libssl3'
check void 'xbps-install -y libgcc libstdc++ libssl3 libcrypto3'
rm bin/bwrap
touch fail
if run_check >/dev/null 2>&1; then exit 1; fi
grep -Fx 'xbps-install -y bubblewrap' calls
mv fail broken
if run_check >/dev/null 2>&1; then exit 1; fi
echo ID=unknown >os-release
: >calls
if run_check >/dev/null 2>&1; then exit 1; fi
[[ ! -s calls ]]
