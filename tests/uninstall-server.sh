#!/usr/bin/env bash
# Exercise the actual host installer and uninstaller against a private manager.
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
unset NUO_HOME
export HOME="$tmp" XDG_CONFIG_HOME="$tmp/config" PREFIX="$tmp/prefix" CARGO_TARGET_DIR="$tmp/target"
export PATH="$tmp/bin:$PATH"
units="$XDG_CONFIG_HOME/systemd/user"
host="$PREFIX/bin/nuo-server"
mkdir -p "$tmp/bin" "$PREFIX/bin" "$CARGO_TARGET_DIR/release" "$XDG_CONFIG_HOME/nuo"
ln -s "$(realpath "$1")" "$CARGO_TARGET_DIR/release/nuo-server"
cat >"$tmp/bin/systemctl" <<'MOCK'
#!/usr/bin/env bash
set -eu
[[ $1 == --user ]]
echo "$*" >>"$HOME/calls"
case "$2" in
    is-active) exit 3 ;;
    show) echo "${FRAGMENT_DIR:-$XDG_CONFIG_HOME/systemd/user}/${!#}" ;;
    disable) [[ -z ${FAIL_STOP:-} ]] ;;
esac
MOCK
chmod +x "$tmp/bin/systemctl"
touch "$PREFIX/bin/nuo" "$XDG_CONFIG_HOME/nuo/config.toml"
install -m 755 "$1" "$host"
"$host" service install
uninstall=./scripts/dev/uninstall.sh
if NUO_HOME="$tmp" "$uninstall"; then exit 1; fi
if PREFIX="$tmp/other" "$uninstall"; then exit 1; fi
if FRAGMENT_DIR="$tmp/other" "$uninstall"; then exit 1; fi
if grep -q 'disable' "$tmp/calls"; then exit 1; fi
if FAIL_STOP=1 "$uninstall"; then exit 1; fi
[[ -x $host && -f $units/nuo-server.service && -f $units/nuo-server.socket ]]
"$uninstall"
grep -Fxq -- '--user disable nuo-server.socket' "$tmp/calls"
grep -Fxq -- '--user disable nuo-server.service' "$tmp/calls"
[[ ! -e $host && ! -e $units/nuo-server.service && ! -e $units/nuo-server.socket ]]
: >"$tmp/calls"
"$uninstall"
[[ ! -s $tmp/calls ]]
# Simulate a partial removal with a missing installed executable.
install -m 755 "$1" "$host"
"$host" service install
rm "$host"
"$uninstall"
[[ ! -e $units/nuo-server.service && ! -e $units/nuo-server.socket ]]
[[ -f $PREFIX/bin/nuo && -f $XDG_CONFIG_HOME/nuo/config.toml ]]
