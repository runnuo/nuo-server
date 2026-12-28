#!/bin/sh
# Nuo release installer — installs verified `nuo` (CLI) and/or `nuo-server`
# binaries from GitHub Releases.
#
# Download and inspect this file before running it with sh.
# https://github.com/runnuo/nuo-server/blob/main/install.sh
# Run 'sh install.sh --help' to see the installation options.

set -eu

REPO="${NUO_RELEASE_REPO:-runnuo/nuo-server}"
MANIFEST_URL_OVERRIDE="${NUO_UPDATE_MANIFEST_URL:-}"
PREFIX="${NUO_PREFIX:-${HOME}/.local}"
VERSION=""
CLI_ONLY=0
SERVER_ONLY=0
INSTALL_CLI=1
INSTALL_SERVER=1
INSTALL_SYSTEMD=1
UNINSTALL=0

# Tracked temporary resources for cleanup on exit.
CLEANUP_TMPDIR=""
CLEANUP_STAGED=""
CLEANUP_LOCK=""

cleanup() {
    if [ -n "$CLEANUP_STAGED" ]; then
        rm -f "$CLEANUP_STAGED"
    fi
    if [ -n "$CLEANUP_LOCK" ]; then
        rmdir "$CLEANUP_LOCK" 2>/dev/null || true
    fi
    if [ -n "$CLEANUP_TMPDIR" ]; then
        rm -rf "$CLEANUP_TMPDIR"
    fi
}
trap cleanup EXIT

usage() {
    cat <<'EOF'
Nuo Installer — install or remove verified Nuo release binaries

USAGE:
  install.sh [OPTIONS]

OPTIONS:
  --cli-only          Install only the `nuo` terminal client
  --server-only       Install only the `nuo-server` daemon host
  --version VERSION   Install a specific release (e.g. v0.1.0 or 0.1.0; default: latest)
  --prefix DIR        Installation prefix (default: ~/.local)
  --no-systemd        Leave systemd user units untouched, including on uninstall
  --uninstall         Remove installed binaries, receipts, and user systemd units
  -h, --help          Show this help message

ENVIRONMENT:
  NUO_PREFIX               Override default installation prefix (~/.local)
  NUO_RELEASE_REPO         Override GitHub release repo (default: runnuo/nuo-server)
  NUO_UPDATE_MANIFEST_URL  Override manifest URL (mirrors / local testing)

EXAMPLES:
  # Local machine (CLI + Server)
  sh install.sh

  # VPS host (Server only)
  sh install.sh --server-only

  # Remote client laptop (CLI only)
  sh install.sh --cli-only
EOF
}

die() {
    printf 'nuo-install: error: %s\n' "$*" >&2
    exit 1
}

info() {
    printf 'nuo-install: %s\n' "$*"
}

need_cmd() {
    command -v "$1" >/dev/null 2>&1 || die "required command '$1' not found"
}

detect_target() {
    _os="$(uname -s)"
    _arch="$(uname -m)"
    case "${_os}:${_arch}" in
        Linux:x86_64 | Linux:amd64)
            printf 'x86_64-unknown-linux-gnu'
            ;;
        Linux:aarch64 | Linux:arm64)
            printf 'aarch64-unknown-linux-gnu'
            ;;
        Darwin:x86_64)
            printf 'x86_64-apple-darwin'
            ;;
        Darwin:arm64 | Darwin:aarch64)
            printf 'aarch64-apple-darwin'
            ;;
        *)
            die "unsupported platform: ${_os} ${_arch}"
            ;;
    esac
}

sha256_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        die "neither sha256sum nor shasum is installed"
    fi
}

verify_sha256() {
    _vs_file="$1"
    _vs_expected="$(printf '%s' "$2" | tr 'A-F' 'a-f')"
    _vs_label="$3"
    _vs_actual="$(sha256_file "$_vs_file" | tr 'A-F' 'a-f')"
    if [ "$_vs_actual" != "$_vs_expected" ]; then
        die "SHA-256 mismatch for ${_vs_label}: expected ${_vs_expected}, got ${_vs_actual}"
    fi
}

fetch() {
    _fetch_url="$1"
    _fetch_dest="$2"
    case "$_fetch_url" in
        https://*)
            curl -q -fsSL --proto '=https' --tlsv1.2 --retry 3 --output "$_fetch_dest" "$_fetch_url"
            ;;
        file://*)
            # Permitted only for local offline/test installs via NUO_UPDATE_MANIFEST_URL.
            case "$MANIFEST_URL_OVERRIDE" in
                file://*) cp "${_fetch_url#file://}" "$_fetch_dest" ;;
                *) die "local files require an explicit file:// manifest" ;;
            esac
            ;;
        *)
            die "refusing non-HTTPS download URL: $_fetch_url"
            ;;
    esac
}

manifest_url() {
    if [ -n "$MANIFEST_URL_OVERRIDE" ]; then
        printf '%s' "$MANIFEST_URL_OVERRIDE"
        return
    fi
    if [ -n "$VERSION" ]; then
        _tag="v${VERSION#v}"
        printf 'https://github.com/%s/releases/download/%s/nuo-release-manifest.json' "$REPO" "$_tag"
    else
        printf 'https://github.com/%s/releases/latest/download/nuo-release-manifest.json' "$REPO"
    fi
}

# Extract `(version, url, sha256)` for `<component>` + `<target>` from manifest JSON.
parse_manifest() {
    _pm_file="$1"
    _pm_component="$2"
    _pm_target="$3"

    if command -v python3 >/dev/null 2>&1; then
        python3 - "$_pm_file" "$_pm_component" "$_pm_target" <<'PY'
import json, sys
path, component, target = sys.argv[1], sys.argv[2], sys.argv[3]
data = json.load(open(path, "r", encoding="utf-8"))
version = str(data.get("version", "")).strip()
group = data.get(component) or {}
entry = group.get(target)
if not version or not isinstance(entry, dict):
    sys.exit(1)
url = str(entry.get("url", "")).strip()
sha = str(entry.get("sha256", "")).strip()
if not url or len(sha) != 64:
    sys.exit(1)
print(f"{version}\t{url}\t{sha}")
PY
    elif command -v jq >/dev/null 2>&1; then
        jq -er --arg c "$_pm_component" --arg t "$_pm_target" \
            'select(.version and .[$c][$t].url and (.[$c][$t].sha256 | length == 64))
             | "\(.version)\t\(.[$c][$t].url)\t\(.[$c][$t].sha256)"' \
            "$_pm_file"
    else
        die "python3 or jq is required to parse nuo-release-manifest.json"
    fi
}

lookup_sha256sum() {
    _ls_sums="$1"
    _ls_name="$2"
    awk -v name="$_ls_name" '$2 == name && length($1) == 64 { print $1; exit }' "$_ls_sums"
}

# Verify every requested download before replacing either installed binary.
stage_component() {
    _ic_component="$1"
    _ic_bin_name="$2"
    _ic_manifest="$3"
    _ic_target="$4"

    _ic_parsed="$(parse_manifest "$_ic_manifest" "$_ic_component" "$_ic_target")" \
        || die "release manifest has no verified '${_ic_component}' artifact for ${_ic_target}"

    _ic_version="$(printf '%s' "$_ic_parsed" | cut -f1)"
    _ic_url="$(printf '%s' "$_ic_parsed" | cut -f2)"
    _ic_expected_sha="$(printf '%s' "$_ic_parsed" | cut -f3)"

    case "$_ic_version" in
        ''|*[!A-Za-z0-9.+-]*) die "invalid manifest version" ;;
    esac
    if [ -n "$VERSION" ] && [ "${VERSION#v}" != "${_ic_version#v}" ]; then
        die "manifest version $_ic_version does not match requested version $VERSION"
    fi
    info "downloading ${_ic_bin_name} ${_ic_version} (${_ic_target})..."
    fetch "$_ic_url" "$tmpdir/$_ic_bin_name"
    verify_sha256 "$tmpdir/$_ic_bin_name" "$_ic_expected_sha" "$_ic_bin_name"
    printf '%s\n' "$_ic_expected_sha" | tr 'A-F' 'a-f' > "$tmpdir/$_ic_bin_name.sha256"
    RELEASE_TAG="v${_ic_version#v}"
}

install_component() {
    _ic_bin_name="$1"
    _ic_receipt_rel="$2"
    _ic_bin_dir="${PREFIX}/bin"
    _ic_dest="${_ic_bin_dir}/${_ic_bin_name}"
    [ ! -d "$_ic_dest" ] || die "binary path is a directory: $_ic_dest"
    mkdir -p "$_ic_bin_dir"
    _ic_staged="$(mktemp "$_ic_bin_dir/.${_ic_bin_name}.install.XXXXXX")"
    CLEANUP_STAGED="$_ic_staged"
    cp "$tmpdir/$_ic_bin_name" "$_ic_staged"
    chmod 0755 "$_ic_staged"

    # Serialize binary + receipt update with concurrent self-updates using the
    # same `.lock` directory protocol as `nuo_host::update::install::ReleaseReceipt`.
    _ic_receipt="${PREFIX}/${_ic_receipt_rel}"
    _ic_receipt_dir="$(dirname "$_ic_receipt")"
    [ ! -d "$_ic_receipt" ] || die "receipt path is a directory: $_ic_receipt"
    mkdir -p "$_ic_receipt_dir"
    _ic_lock="${_ic_receipt_dir}/.lock"
    mkdir "$_ic_lock" 2>/dev/null || die "cannot lock ${_ic_receipt_dir} (another install or update is running)"
    CLEANUP_LOCK="$_ic_lock"

    mv -f "$_ic_staged" "$_ic_dest"
    CLEANUP_STAGED=""

    CLEANUP_STAGED="$(mktemp "${_ic_receipt}.XXXXXX")"
    cp "$tmpdir/$_ic_bin_name.sha256" "$CLEANUP_STAGED"
    mv -f "$CLEANUP_STAGED" "$_ic_receipt"
    CLEANUP_STAGED=""

    rmdir "$_ic_lock"
    CLEANUP_LOCK=""

    info "installed ${_ic_bin_name} ${RELEASE_TAG} -> ${_ic_dest}"
}

install_systemd_units() {
    _su_tag="$1"
    _su_tmpdir="$2"

    [ "$(uname -s)" = "Linux" ] || return 0
    command -v systemctl >/dev/null 2>&1 || return 0

    _su_base="https://github.com/${REPO}/releases/download/${_su_tag}"
    _su_sums="${_su_tmpdir}/SHA256SUMS"
    _su_svc="${_su_tmpdir}/nuo-server.service"
    _su_sock="${_su_tmpdir}/nuo-server.socket"

    if ! fetch "${_su_base}/SHA256SUMS" "$_su_sums" 2>/dev/null; then
        info "SHA256SUMS not present in release ${_su_tag}; skipping systemd unit installation"
        return 0
    fi

    _su_svc_sha="$(lookup_sha256sum "$_su_sums" "nuo-server.service")"
    _su_sock_sha="$(lookup_sha256sum "$_su_sums" "nuo-server.socket")"
    if [ -z "$_su_svc_sha" ] || [ -z "$_su_sock_sha" ]; then
        info "systemd unit templates not listed in SHA256SUMS for ${_su_tag}; skipping unit installation"
        return 0
    fi

    fetch "${_su_base}/nuo-server.service" "$_su_svc"
    verify_sha256 "$_su_svc" "$_su_svc_sha" "nuo-server.service"
    fetch "${_su_base}/nuo-server.socket" "$_su_sock"
    verify_sha256 "$_su_sock" "$_su_sock_sha" "nuo-server.socket"

    _su_dir="${XDG_CONFIG_HOME:-${HOME}/.config}/systemd/user"
    mkdir -p "$_su_dir"

    # Avoid ambiguous unit syntax. Normal paths, spaces and percent signs work.
    # Escape quotes and backslashes before treating the path as sed replacement text.
    _su_escaped_bin="$(printf '%s' "${PREFIX}/bin/nuo-server" | sed 's/%/%%/g; s/["\\]/\\&/g; s/[&|\\]/\\&/g')"
    sed "s|^ExecStart=.*|ExecStart=\"${_su_escaped_bin}\"|" "$_su_svc" > "${_su_dir}/nuo-server.service"
    cp "$_su_sock" "${_su_dir}/nuo-server.socket"

    if systemctl --user daemon-reload >/dev/null 2>&1; then
        info "installed verified systemd user units in ${_su_dir} (daemon reloaded)"
    else
        info "installed verified systemd user units in ${_su_dir}"
    fi
}

do_uninstall() {
    if [ "$INSTALL_SERVER" -eq 1 ]; then
        if [ "$INSTALL_SYSTEMD" -eq 1 ]; then
            if command -v systemctl >/dev/null 2>&1; then
                systemctl --user disable --now nuo-server.socket nuo-server.service >/dev/null 2>&1 || true
            fi
            _un_unit_dir="${XDG_CONFIG_HOME:-${HOME}/.config}/systemd/user"
            rm -f "${_un_unit_dir}/nuo-server.service" "${_un_unit_dir}/nuo-server.socket"
            if command -v systemctl >/dev/null 2>&1; then
                systemctl --user daemon-reload >/dev/null 2>&1 || true
            fi
        fi
        rm -f "${PREFIX}/bin/nuo-server" "${PREFIX}/share/nuo-server/installer/server.sha256"
        info "removed nuo-server from ${PREFIX}"
    fi
    if [ "$INSTALL_CLI" -eq 1 ]; then
        rm -f "${PREFIX}/bin/nuo" "${PREFIX}/share/nuo-cli/installer/cli.sha256"
        info "removed nuo from ${PREFIX}"
    fi
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --cli-only)
            CLI_ONLY=1
            ;;
        --server-only)
            SERVER_ONLY=1
            ;;
        --version= | --prefix=)
            die "empty option value: $1"
            ;;
        --version)
            shift
            [ "$#" -gt 0 ] || die "--version requires a value"
            [ -n "$1" ] || die "--version requires a value"
            VERSION="$1"
            ;;
        --version=*)
            VERSION="${1#--version=}"
            ;;
        --prefix)
            shift
            [ "$#" -gt 0 ] || die "--prefix requires a directory"
            PREFIX="$1"
            ;;
        --prefix=*)
            PREFIX="${1#--prefix=}"
            ;;
        --no-systemd)
            INSTALL_SYSTEMD=0
            ;;
        --uninstall)
            UNINSTALL=1
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            die "unknown option '$1' (run with --help for usage)"
            ;;
    esac
    shift
done

if [ "$CLI_ONLY" -eq 1 ] && [ "$SERVER_ONLY" -eq 1 ]; then
    die "--cli-only and --server-only are mutually exclusive"
fi
if [ "$CLI_ONLY" -eq 1 ]; then
    INSTALL_CLI=1
    INSTALL_SERVER=0
elif [ "$SERVER_ONLY" -eq 1 ]; then
    INSTALL_CLI=0
    INSTALL_SERVER=1
fi

case "$PREFIX" in
    '') die "--prefix requires a directory" ;;
    /*) ;;
    *) PREFIX="$PWD/$PREFIX" ;;
esac
case "$PREFIX" in
    *[[:cntrl:]]*) die "invalid character in --prefix" ;;
esac
case "$VERSION" in
    v|*[!A-Za-z0-9.+-]*) die "invalid release version" ;;
esac

if [ "$UNINSTALL" -eq 1 ]; then
    do_uninstall
    exit 0
fi

need_cmd curl
target="$(detect_target)"
tmpdir="$(mktemp -d)"
CLEANUP_TMPDIR="$tmpdir"

m_url="$(manifest_url)"
manifest_file="${tmpdir}/nuo-release-manifest.json"
info "fetching release manifest from ${m_url}..."
fetch "$m_url" "$manifest_file" ||
    die "no release manifest available at $m_url. For source builds see https://github.com/runnuo/nuo-server#quick-start"

RELEASE_TAG=""
if [ "$INSTALL_SERVER" -eq 1 ]; then
    stage_component server nuo-server "$manifest_file" "$target"
fi
if [ "$INSTALL_CLI" -eq 1 ]; then
    stage_component cli nuo "$manifest_file" "$target"
fi
if [ "$INSTALL_SERVER" -eq 1 ]; then
    install_component nuo-server share/nuo-server/installer/server.sha256
fi
if [ "$INSTALL_CLI" -eq 1 ]; then
    install_component nuo share/nuo-cli/installer/cli.sha256
fi
if [ "$INSTALL_SERVER" -eq 1 ] && [ "$INSTALL_SYSTEMD" -eq 1 ] && [ -z "$MANIFEST_URL_OVERRIDE" ]; then
    install_systemd_units "$RELEASE_TAG" "$tmpdir"
fi

case ":${PATH}:" in
    *":${PREFIX}/bin:"*) ;;
    *)
        printf '\n  Add %s/bin to your PATH to run Nuo commands directly.\n' "$PREFIX"
        ;;
esac

if [ "$INSTALL_SERVER" -eq 1 ] && [ "$INSTALL_SYSTEMD" -eq 1 ] && [ -z "$MANIFEST_URL_OVERRIDE" ]; then
    cat <<'EOF'

Next steps for nuo-server:
  • First install (systemd): systemctl --user enable --now nuo-server.socket
  • Upgrading an active service: systemctl --user restart nuo-server.service
  • Future self-updates: nuo-server update
EOF
fi

if [ "$INSTALL_CLI" -eq 1 ]; then
    cat <<'EOF'

Next steps for nuo CLI:
  • Check status: nuo status
  • Start TUI:    nuo
  • Self-update:  nuo update
EOF
fi
