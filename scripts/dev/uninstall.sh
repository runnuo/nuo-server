#!/usr/bin/env bash
# Withdraw user activation and stop the service before removing the executable.
set -euo pipefail
if (( $# )); then echo "Usage: $0" >&2; exit 2; fi
if [[ -n ${NUO_HOME:-} ]]; then
    echo "Unset NUO_HOME to remove the per-user server." >&2
    exit 2
fi

if [[ -e "${PREFIX:-$HOME/.local}/share/nuo/installer/server.sha256" ]]; then
    echo "This server is managed by an external release installer; remove it with that installer." >&2
    exit 1
fi

server="${PREFIX:-$HOME/.local}/bin/nuo-server"
if [[ -L $server || ( -e $server && ( ! -f $server || ! -O $server ) ) ]]; then
    echo "Refusing to remove a link or a file outside your ownership: $server" >&2
    exit 1
fi

# PREFIX selects the binary. Each user has just one service registration.
# Check the executable path before touching that shared registration.
socket=""
case "$(uname -s)" in
    Linux)
        units="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
        service="$units/nuo-server.service"
        socket="$units/nuo-server.socket"
        ;;
    Darwin) service="$HOME/Library/LaunchAgents/com.runnuo.nuo-server.plist" ;;
    *) echo "Requires user systemd or launchd" >&2; exit 1 ;;
esac

if [[ -L $service || -L $socket || ( -e $service && ! -f $service ) ]]; then
    echo "Refusing to unregister a link or non-regular service file." >&2
    exit 1
fi
if [[ -f $service ]]; then
    if [[ -n $socket ]]; then
        registered=$(sed -n 's/^ExecStart=//p' "$service")
    else
        registered=$(plutil -extract ProgramArguments.0 raw -o - "$service")
    fi
    expected="$server"
    if [[ -d $(dirname -- "$server") ]]; then
        expected="$(cd -P -- "$(dirname -- "$server")" && pwd)/nuo-server"
    fi
    if [[ -z $registered || $registered != "$expected" ]]; then
        echo "Service registration does not match $server. Check PREFIX." >&2
        exit 1
    fi
fi

if [[ -e $service || -e $socket ]]; then
    # Recover a partial uninstall with the checkout's own build if the installed
    # executable is already gone. Never pick up another installation from PATH.
    unset NUO_MISSING_SERVER
    host="$server"
    if [[ ! -e $host ]]; then
        repo="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
        target="${CARGO_TARGET_DIR:-target}"
        [[ $target == /* ]] || target="$repo/$target"
        host="$target/release/nuo-server"
        export NUO_MISSING_SERVER="${expected:-$server}"
    fi
    if [[ ! -x $host ]]; then
        echo "Service files remain. Build nuo-server --release to retry cleanup." >&2
        exit 1
    fi
    "$host" service uninstall
fi
rm -f -- "$server"
echo "Server uninstalled ($server)." >&2
