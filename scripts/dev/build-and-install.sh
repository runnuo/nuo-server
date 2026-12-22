#!/usr/bin/env bash
# Build this checkout, install `nuo-server` and its systemd user units into the
# per-user prefix, and reload the systemd user manager. Process lifecycle
# (`start`, `stop`, `restart`) belongs to the OS supervisor and is never
# invoked by this script.
#
# Uses the `dev_fast` profile by default (incremental, no LTO, optimized) for
# fast local iteration. Pass `--release` for the shipping profile, or
# `--no-build` to install the already-built binary for that profile.
set -euo pipefail

if [[ -n ${NUO_HOME:-} ]]; then
    echo "Unset NUO_HOME to manage the per-user server." >&2
    exit 2
fi

profile=dev_fast
no_build=0
while (( $# )); do
    case "$1" in
        --release)
            profile=release
            shift
            ;;
        --no-build)
            no_build=1
            shift
            ;;
        *)
            echo "Usage: $0 [--release] [--no-build]" >&2
            exit 2
            ;;
    esac
done

repo="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
prefix="${PREFIX:-$HOME/.local}"
if [[ -e "$prefix/share/nuo-server/installer/server.sha256" ]]; then
    echo "This server is managed by an external release installer; update it with that installer." >&2
    exit 1
fi

dst="$prefix/bin/nuo-server"
target="${CARGO_TARGET_DIR:-target}"
[[ $target == /* ]] || target="$repo/$target"
built="$target/$profile/nuo-server"

if [[ $no_build == 0 ]]; then
    (cd "$repo" && cargo build --locked --profile "$profile" --bin nuo-server)
fi
[[ -x $built ]] || { echo "missing $profile binary: $built" >&2; exit 1; }

if [[ -L $dst || ( -e $dst && ( ! -f $dst || ! -O $dst ) ) ]]; then
    echo "Refusing to replace a link or a file outside your ownership: $dst" >&2
    exit 1
fi

unit_dir="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
service_unit="$unit_dir/nuo-server.service"
socket_unit="$unit_dir/nuo-server.socket"
for unit in "$service_unit" "$socket_unit"; do
    if [[ -L $unit || ( -e $unit && ( ! -f $unit || ! -O $unit ) ) ]]; then
        echo "Refusing to replace a link or a file outside your ownership: $unit" >&2
        exit 1
    fi
done

mkdir -p "$prefix/bin" "$unit_dir"
resolved_dst="$(cd -- "$(dirname -- "$dst")" && pwd)/$(basename -- "$dst")"
if [[ $resolved_dst =~ [[:space:]%\;\"\'\\#] ]]; then
    echo "Server path contains characters invalid for unquoted systemd ExecStart: $resolved_dst" >&2
    exit 1
fi

escaped_dst="${resolved_dst//\\/\\\\}"
escaped_dst="${escaped_dst//&/\\&}"
escaped_dst="${escaped_dst//|/\\|}"

# Stage binary and rendered unit files completely before replacing any live
# target so a preflight or render failure never leaves a partial install.
tmp_bin="$(mktemp "$prefix/bin/.nuo-server-install.XXXXXX")"
tmp_svc="$(mktemp "$unit_dir/.nuo-server.service.XXXXXX")"
tmp_sock="$(mktemp "$unit_dir/.nuo-server.socket.XXXXXX")"
trap 'rm -f -- "$tmp_bin" "$tmp_svc" "$tmp_sock"' EXIT

install -m 755 "$built" "$tmp_bin"
sed "s|^ExecStart=%h/.local/bin/nuo-server\$|ExecStart=$escaped_dst|" \
    "$repo/deploy/systemd/nuo-server.service" > "$tmp_svc"
if ! grep -qxF "ExecStart=$resolved_dst" "$tmp_svc"; then
    echo "Failed to render ExecStart in $repo/deploy/systemd/nuo-server.service" >&2
    exit 1
fi
cp -- "$repo/deploy/systemd/nuo-server.socket" "$tmp_sock"
chmod 600 "$tmp_svc" "$tmp_sock"

mv -f -- "$tmp_bin" "$dst"
mv -f -- "$tmp_svc" "$service_unit"
mv -f -- "$tmp_sock" "$socket_unit"
trap - EXIT

echo "Installed nuo-server ($profile) -> $dst" >&2

if command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; then
    systemctl --user daemon-reload
    state="$(systemctl --user is-active nuo-server.service 2>/dev/null || true)"
    if [[ $state == active || $state == activating || $state == reloading ]]; then
        echo "nuo-server.service is running (previous binary); restart with: systemctl --user restart nuo-server.service" >&2
    else
        echo "Start with: systemctl --user enable --now nuo-server.socket" >&2
    fi
else
    echo "systemd user manager not reachable; units written to $unit_dir" >&2
fi
