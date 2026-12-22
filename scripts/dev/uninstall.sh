#!/usr/bin/env bash
# Stop and disable the per-user systemd units and remove `nuo-server`.
set -euo pipefail

if (( $# )); then
    echo "Usage: $0" >&2
    exit 2
fi
if [[ -n ${NUO_HOME:-} ]]; then
    echo "Unset NUO_HOME to remove the per-user server." >&2
    exit 2
fi

prefix="${PREFIX:-$HOME/.local}"
if [[ -e "$prefix/share/nuo-server/installer/server.sha256" ]]; then
    echo "This server is managed by an external release installer; remove it with that installer." >&2
    exit 1
fi

server="$prefix/bin/nuo-server"
unit_dir="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
service_unit="$unit_dir/nuo-server.service"
socket_unit="$unit_dir/nuo-server.socket"

for path in "$server" "$service_unit" "$socket_unit"; do
    if [[ -L $path || ( -e $path && ( ! -f $path || ! -O $path ) ) ]]; then
        echo "Refusing to remove a link or a file outside your ownership: $path" >&2
        exit 1
    fi
done

if command -v systemctl >/dev/null 2>&1; then
    systemctl --user stop nuo-server.socket nuo-server.service 2>/dev/null || true
    systemctl --user disable nuo-server.socket nuo-server.service 2>/dev/null || true
fi

rm -f -- "$service_unit" "$socket_unit"

if command -v systemctl >/dev/null 2>&1; then
    systemctl --user daemon-reload 2>/dev/null || true
fi

rm -f -- "$server"
echo "Server uninstalled ($server)." >&2
