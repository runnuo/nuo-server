#!/usr/bin/env bash
# Inject a failed service start after simulated migration. No operator units.
set -euo pipefail
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
export HOME="$root" PREFIX="$root/old" CARGO_TARGET_DIR="$root/new" XDG_CONFIG_HOME="$root/config"
export PATH="$root/bin:/usr/bin:/bin"
unset NUO_HOME XDG_STATE_HOME NUO_DATA_DIR NUO_CONFIG_DIR NUO_STATE_DIR NUO_CACHE_DIR
export XDG_RUNTIME_DIR="$root/run" XDG_DATA_HOME="$root/share"
server="$PREFIX/bin/nuo-server"
candidate="$CARGO_TARGET_DIR/release/nuo-server"
units="$XDG_CONFIG_HOME/systemd/user"
mkdir -p "$HOME/bin" "$units" "$PREFIX/bin" "$CARGO_TARGET_DIR/release" "$HOME/share/nuo"
cat >"$HOME/bin/systemctl" <<'MOCK'
#!/bin/bash
echo "$*" >>"$HOME/calls"
case "$2" in
    is-active) [[ $4 == nuo-server.socket ]] ;;
    show-environment)
        env | grep -E '^(HOME|XDG_.*)='
        if [[ -f $HOME/override ]]; then echo NUO_HOME=/other; fi ;;
    show) if [[ $4 == FragmentPath ]]; then echo "$XDG_CONFIG_HOME/systemd/user/${!#}"; fi ;;
esac
MOCK
cat >"$candidate" <<'MOCK'
#!/bin/bash
case "$1" in
    --print-systemd-unit)
        if [[ $2 == service ]]; then echo "ExecStart=$0"; else echo socket; fi ;;
    --version) echo 'nuo-server 0.0.1' ;;
    --print-data-path) echo "$HOME/share/nuo" ;;
    service)
        if [[ $2 == start ]]; then
            echo migrated > "$HOME/share/nuo/history"
            exit 42
        fi ;;
    *) exit 3 ;;
esac
MOCK
chmod +x "$HOME/bin/systemctl" "$candidate"
echo previous >"$server"
chmod +x "$server"
echo "ExecStart=$server" >"$units/nuo-server.service"
echo socket >"$units/nuo-server.socket"
echo original >"$HOME/share/nuo/history"
if scripts/dev/build-install-restart.sh --no-build 2>"$root/errors"; then exit 1; fi
grep -q 'exit status 42' "$root/errors" || { cat "$root/errors"; exit 1; }
grep -qx previous "$server"
grep -qx original "$HOME/share/nuo/history"
grep -qx migrated "$HOME"/share/.nuo-rollback-*/failed-data/history
grep -qx -- '--user start nuo-server.socket' "$HOME/calls"
: >"$HOME/calls"
touch "$HOME/override"
if scripts/dev/build-install-restart.sh --no-build 2>"$root/errors"; then exit 1; fi
grep -q 'custom path NUO_HOME' "$root/errors"
! grep -q -- '--user stop' "$HOME/calls"
rm "$HOME/override"
touch "$HOME/share/nuo/nuo.db.owner.lock"
if flock "$HOME/share/nuo/nuo.db.owner.lock" scripts/dev/build-install-restart.sh --no-build 2>"$root/errors"; then exit 1; fi
grep -q 'BlockingIOError' "$root/errors"
grep -qx previous "$server"
grep -qx original "$HOME/share/nuo/history"
: >"$HOME/calls"
ln -sf "$candidate" "$server"
if scripts/dev/build-install-restart.sh --no-build 2>"$root/errors"; then exit 1; fi
[[ ! -s $HOME/calls ]]
echo 'upgrade preflight and rollback passed'
